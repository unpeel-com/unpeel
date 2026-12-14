//! Page, list, tab, and footer components rendered with Ratatui.
//!
//! A [`Page`] is plain data (title, optional tabs, toolbar, and back action,
//! a [`List`] or [`Content`] body, and footer actions); its widget paints it
//! and [`Page::layout`] exposes the same rectangles for mouse hit testing.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use crate::{
    Content, ContentState, ContentTheme, KitTheme, ListPageBehavior, ListState,
    SELECTABLE_LEFT_PADDING, SelectableRow, TerminalPointerPhase, TerminalPointerState,
    VerticalScrollbar,
};

/// Visual intent for a screen-level footer action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FooterActionRole {
    #[default]
    Default,
    Danger,
}

/// One action in an ordered screen footer.
///
/// `accelerator` uses a closed one-key grammar: one printable ASCII
/// character, `ctrl+<alphanumeric>`, or `escape`, `enter`, and `space`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FooterAction {
    pub id: String,
    pub label: String,
    pub action: String,
    pub accelerator: Option<String>,
    pub role: FooterActionRole,
    pub disabled: bool,
    /// The action is in progress; a braille spinner animates beside the
    /// label.
    pub busy: bool,
}

impl FooterAction {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            action: action.into(),
            accelerator: None,
            role: FooterActionRole::Default,
            disabled: false,
            busy: false,
        }
    }

    /// Marks the action as in progress; see [`Self::busy`].
    #[must_use]
    pub const fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    #[must_use]
    pub fn accelerator(mut self, accelerator: impl Into<String>) -> Self {
        self.accelerator = Some(accelerator.into());
        self
    }

    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    #[must_use]
    pub fn accelerator_label(&self) -> Option<String> {
        self.accelerator.as_deref().map(|accelerator| {
            accelerator.strip_prefix("ctrl+").map_or_else(
                || match accelerator {
                    "escape" => "Esc".to_owned(),
                    "enter" => "Enter".to_owned(),
                    "space" => "Space".to_owned(),
                    _ => accelerator.to_owned(),
                },
                |key| format!("^{}", key.to_ascii_uppercase()),
            )
        })
    }

    /// Matches one terminal key without introducing an App-side keymap.
    #[must_use]
    pub fn matches_key(&self, key: &KeyEvent) -> bool {
        if self.disabled || key.kind != KeyEventKind::Press {
            return false;
        }
        let Some(accelerator) = self.accelerator.as_deref() else {
            return false;
        };
        let command_modifiers = KeyModifiers::CONTROL
            | KeyModifiers::ALT
            | KeyModifiers::SUPER
            | KeyModifiers::HYPER
            | KeyModifiers::META;
        if let Some(character) = accelerator.strip_prefix("ctrl+") {
            return key.modifiers.contains(KeyModifiers::CONTROL)
                && !key
                    .modifiers
                    .intersects(command_modifiers - KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char(candidate) if character.chars().next().is_some_and(|expected| candidate.eq_ignore_ascii_case(&expected)));
        }
        if key.modifiers.intersects(command_modifiers) {
            return false;
        }
        match accelerator {
            "escape" => key.code == KeyCode::Esc,
            "enter" => key.code == KeyCode::Enter,
            "space" => key.code == KeyCode::Char(' '),
            character => {
                matches!(key.code, KeyCode::Char(candidate) if character.starts_with(candidate))
            }
        }
    }
}

/// Ordered Page-level footer actions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FooterActions {
    pub actions: Vec<FooterAction>,
}

impl FooterActions {
    #[must_use]
    pub fn new(actions: impl IntoIterator<Item = FooterAction>) -> Self {
        Self {
            actions: actions.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    #[must_use]
    pub fn action_for_key(&self, key: &KeyEvent) -> Option<&FooterAction> {
        self.actions.iter().find(|action| action.matches_key(key))
    }

    /// Resolves a pointer against the exact compact terminal hint geometry.
    #[must_use]
    pub fn action_at(
        &self,
        position: ratatui::layout::Position,
        area: Rect,
    ) -> Option<&FooterAction> {
        if !area.contains(position) {
            return None;
        }
        let mut x = area.x.saturating_add(2);
        for action in &self.actions {
            let key_width = action
                .accelerator_label()
                .as_deref()
                .map_or(0, UnicodeWidthStr::width);
            let separator = usize::from(key_width > 0);
            let width = key_width
                .saturating_add(separator)
                .saturating_add(UnicodeWidthStr::width(action.label.as_str()));
            let end = x.saturating_add(u16::try_from(width).unwrap_or(u16::MAX));
            if position.x >= x && position.x < end && !action.disabled {
                return Some(action);
            }
            x = end.saturating_add(2);
        }
        None
    }

    #[must_use]
    pub const fn widget(&self) -> FooterActionsWidget<'_> {
        FooterActionsWidget {
            footer: self,
            style: Style::new(),
            key_style: Style::new().add_modifier(Modifier::BOLD),
            label_style: Style::new(),
            danger_style: Style::new(),
            disabled_style: Style::new().add_modifier(Modifier::DIM),
            hover_style: Style::new().add_modifier(Modifier::UNDERLINED),
            pressed_style: Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD),
            pointer: TerminalPointerState::new(),
            spinner_frame: 0,
        }
    }
}

/// Compact key-hint bar used by every Ratatui screen-root interpreter.
pub struct FooterActionsWidget<'a> {
    footer: &'a FooterActions,
    style: Style,
    key_style: Style,
    label_style: Style,
    danger_style: Style,
    disabled_style: Style,
    hover_style: Style,
    pressed_style: Style,
    pointer: TerminalPointerState,
    spinner_frame: usize,
}

impl FooterActionsWidget<'_> {
    /// Frame for the braille spinner drawn beside busy actions.
    #[must_use]
    pub const fn spinner_frame(mut self, frame: usize) -> Self {
        self.spinner_frame = frame;
        self
    }

    #[must_use]
    pub const fn styles(
        mut self,
        style: Style,
        key_style: Style,
        label_style: Style,
        danger_style: Style,
        disabled_style: Style,
    ) -> Self {
        self.style = style;
        self.key_style = key_style;
        self.label_style = label_style;
        self.danger_style = danger_style;
        self.disabled_style = disabled_style;
        self
    }

    /// Supplies hover/press state. Action identity remains in the immutable
    /// [`FooterActions`] value.
    #[must_use]
    pub const fn pointer(mut self, pointer: TerminalPointerState) -> Self {
        self.pointer = pointer;
        self
    }

    #[must_use]
    pub const fn interaction_styles(mut self, hover: Style, pressed: Style) -> Self {
        self.hover_style = hover;
        self.pressed_style = pressed;
        self
    }
}

impl Widget for FooterActionsWidget<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        buffer.set_style(area, self.style);
        let mut spans = vec![Span::raw("  ")];
        let mut x = area.x.saturating_add(2);
        for (index, action) in self.footer.actions.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("  "));
                x = x.saturating_add(2);
            }
            let mut action_style = if action.disabled {
                self.disabled_style
            } else if action.role == FooterActionRole::Danger {
                self.danger_style
            } else {
                self.label_style
            };
            let accelerator = action.accelerator_label();
            let key_width = accelerator.as_deref().map_or(0, UnicodeWidthStr::width);
            let spinner_width = usize::from(action.busy) * 2;
            let width = key_width
                .saturating_add(usize::from(key_width > 0))
                .saturating_add(spinner_width)
                .saturating_add(UnicodeWidthStr::width(action.label.as_str()));
            let hit = Rect::new(
                x,
                area.y,
                u16::try_from(width)
                    .unwrap_or(u16::MAX)
                    .min(area.right().saturating_sub(x)),
                1,
            );
            let phase = if action.disabled {
                TerminalPointerPhase::Idle
            } else {
                self.pointer.phase(hit)
            };
            action_style = match phase {
                TerminalPointerPhase::Idle => action_style,
                TerminalPointerPhase::Hovered => action_style.patch(self.hover_style),
                TerminalPointerPhase::Pressed => action_style.patch(self.pressed_style),
            };
            if let Some(accelerator) = accelerator {
                let key_style = if action.disabled {
                    self.disabled_style
                } else {
                    match phase {
                        TerminalPointerPhase::Idle => self.key_style,
                        TerminalPointerPhase::Hovered => self.key_style.patch(self.hover_style),
                        TerminalPointerPhase::Pressed => self.key_style.patch(self.pressed_style),
                    }
                };
                spans.push(Span::styled(accelerator, key_style));
                spans.push(Span::styled(" ", action_style));
            }
            if action.busy {
                spans.push(Span::styled(
                    format!("{} ", crate::spinner_glyph(self.spinner_frame)),
                    if action.disabled {
                        self.key_style
                    } else {
                        action_style
                    },
                ));
            }
            spans.push(Span::styled(action.label.clone(), action_style));
            x = x.saturating_add(u16::try_from(width).unwrap_or(u16::MAX));
        }
        Line::from(spans).render(area, buffer);
    }
}

/// Foreground treatment for row text and status symbols.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListItemTone {
    #[default]
    Default,
    Muted,
    Info,
    Success,
    Warning,
    Danger,
}

/// Compact leading state such as `M`, `A`, `D`, or an issue number/state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusSymbol {
    pub symbol: String,
    pub label: String,
    pub tone: ListItemTone,
}

impl StatusSymbol {
    #[must_use]
    pub fn new(symbol: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            symbol: symbol.into(),
            label: label.into(),
            tone: ListItemTone::Default,
        }
    }

    #[must_use]
    pub const fn tone(mut self, tone: ListItemTone) -> Self {
        self.tone = tone;
        self
    }
}

/// Controls allowed in a ListItem's trailing slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListItemSlot {
    Status(StatusSymbol),
}

impl ListItemSlot {
    #[must_use]
    pub const fn status(status: StatusSymbol) -> Self {
        Self::Status(status)
    }
}

/// How a terminal List lays out each row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListRowLayout {
    /// One terminal row per item: detail follows the label and the value is
    /// right-aligned (the historical behavior).
    #[default]
    Inline,
    /// Two text rows per item: label and slots on the first, detail and value
    /// left-aligned in the value tone beneath it.
    Stacked,
}

impl ListRowLayout {
    /// Resolves the layout for a concrete row width.
    #[must_use]
    pub const fn is_stacked(self) -> bool {
        matches!(self, Self::Stacked)
    }
}

/// One keyed row in a [`List`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub value: Option<String>,
    pub trailing: Option<ListItemSlot>,
}

impl ListItem {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: None,
            value: None,
            trailing: None,
        }
    }

    /// Secondary row text, inline after the label or beneath it in a
    /// stacked list.
    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Trailing read-only value such as a quota, date, or status.
    #[must_use]
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    #[must_use]
    pub fn trailing(mut self, slot: ListItemSlot) -> Self {
        self.trailing = Some(slot);
        self
    }

    /// Terminal rows this item needs in the given layout.
    #[must_use]
    pub fn row_height(&self, stacked: bool) -> u16 {
        1 + u16::from(stacked && (self.detail.is_some() || self.value.is_some()))
    }
}

/// A keyed collection that contains only [`ListItem`] rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    pub id: String,
    pub items: Vec<ListItem>,
    pub empty_message: String,
    pub selected_id: Option<String>,
    pub scroll_padding: u16,
    pub page_overlap: u16,
    pub page_behavior: ListPageBehavior,
    /// Inline (one row per item) or stacked (two rows per item).
    pub row_layout: ListRowLayout,
}

impl List {
    #[must_use]
    pub fn new(id: impl Into<String>, items: Vec<ListItem>) -> Self {
        Self {
            id: id.into(),
            items,
            empty_message: String::new(),
            selected_id: None,
            scroll_padding: 0,
            page_overlap: 1,
            page_behavior: ListPageBehavior::Selection,
            row_layout: ListRowLayout::Inline,
        }
    }

    #[must_use]
    pub const fn row_layout(mut self, layout: ListRowLayout) -> Self {
        self.row_layout = layout;
        self
    }

    /// Terminal rows each item needs at `row_width` under this list's layout.
    #[must_use]
    pub fn row_heights(&self) -> Vec<u16> {
        let stacked = self.row_layout.is_stacked();
        self.items
            .iter()
            .map(|item| item.row_height(stacked))
            .collect()
    }

    #[must_use]
    pub fn empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = message.into();
        self
    }

    #[must_use]
    pub fn selected(mut self, item_id: impl Into<String>) -> Self {
        self.selected_id = Some(item_id.into());
        self
    }

    /// The List widget for this list and its navigation state.
    #[must_use]
    pub fn widget<'a>(&'a self, state: &'a mut ListState) -> ListWidget<'a> {
        ListWidget {
            list: self,
            state,
            theme: PageTheme::default(),
        }
    }
}

/// Containers currently accepted by a Page's body region.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageBodySlot {
    List(List),
    Content(Content),
}

impl PageBodySlot {}

/// A persistent navigation destination above the Page title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageTab {
    pub id: String,
    pub label: String,
    pub action: String,
    pub selected: bool,
}

impl PageTab {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            action: action.into(),
            selected: false,
        }
    }

    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

/// A compact top-right action with an optional menu of related commands.
/// Uses the same action and menu vocabulary as the footer and context menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageToolbar {
    pub primary: FooterAction,
    pub menu: Option<crate::MenuSpec>,
}

impl PageToolbar {
    pub fn new(primary: FooterAction) -> Self {
        Self {
            primary,
            menu: None,
        }
    }
    pub fn menu(mut self, menu: crate::MenuSpec) -> Self {
        self.menu = Some(menu);
        self
    }

    /// Shared paint/hit rectangles, clipping the title before the control.
    pub fn areas(&self, title: Rect) -> (Rect, Rect) {
        let menu_width = if self.menu.is_some() { 3 } else { 0 };
        let width = (UnicodeWidthStr::width(self.primary.label.as_str())
            + usize::from(self.primary.busy) * 2
            + 2
            + menu_width)
            .min(u16::MAX as usize) as u16;
        let width = width.min(title.width.saturating_sub(5));
        let menu_width = (menu_width as u16).min(width);
        let x = title.right().saturating_sub(width);
        (
            Rect::new(x, title.y, width - menu_width, title.height.min(1)),
            Rect::new(
                title.right() - menu_width,
                title.y,
                menu_width,
                title.height.min(1),
            ),
        )
    }

    pub fn action(&self, id: &str, action: &str) -> bool {
        (!self.primary.disabled
            && !self.primary.busy
            && self.primary.id == id
            && self.primary.action == action)
            || self.menu.as_ref().is_some_and(|menu| {
                menu.items
                    .iter()
                    .any(|item| !item.disabled && item.id == id && item.action == action)
            })
    }
}

/// Top-level data/document container with named, constrained regions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub tabs: Vec<PageTab>,
    pub toolbar: Option<PageToolbar>,
    pub back: Option<String>,
    pub body: PageBodySlot,
    pub footer: FooterActions,
}

impl Page {
    pub fn toolbar(mut self, toolbar: PageToolbar) -> Self {
        self.toolbar = Some(toolbar);
        self
    }

    #[must_use]
    pub fn tabs(mut self, tabs: impl IntoIterator<Item = PageTab>) -> Self {
        self.tabs = tabs.into_iter().collect();
        self
    }

    /// Shared drawing and hit-test geometry, including narrow terminal panes.
    #[must_use]
    pub fn tab_at(&self, position: ratatui::layout::Position, area: Rect) -> Option<&PageTab> {
        self.tab_areas(area)
            .into_iter()
            .find(|(_, rect)| rect.contains(position))
            .map(|(tab, _)| tab)
    }

    fn tab_areas(&self, area: Rect) -> Vec<(&PageTab, Rect)> {
        let count = self.tabs.len().max(1) as u16;
        self.tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let start = u32::from(area.width) * index as u32 / u32::from(count);
                let end = u32::from(area.width) * (index + 1) as u32 / u32::from(count);
                (
                    tab,
                    Rect::new(
                        area.x + start as u16,
                        area.y,
                        (end - start) as u16,
                        area.height.min(1),
                    ),
                )
            })
            .collect()
    }

    #[must_use]
    pub fn new(title: impl Into<String>, list: List) -> Self {
        Self {
            title: title.into(),
            tabs: Vec::new(),
            toolbar: None,
            back: None,
            body: PageBodySlot::List(list),
            footer: FooterActions::default(),
        }
    }

    /// Creates a document/detail Page whose body is deliberately read-only.
    #[must_use]
    pub fn with_content(title: impl Into<String>, content: Content) -> Self {
        Self {
            title: title.into(),
            tabs: Vec::new(),
            toolbar: None,
            back: None,
            body: PageBodySlot::Content(content),
            footer: FooterActions::default(),
        }
    }

    /// The List body, when this Page shows one.
    #[must_use]
    pub const fn list(&self) -> Option<&List> {
        match &self.body {
            PageBodySlot::List(list) => Some(list),
            PageBodySlot::Content(_) => None,
        }
    }

    /// The read-only Content body, when this Page shows one.
    #[must_use]
    pub const fn content(&self) -> Option<&Content> {
        match &self.body {
            PageBodySlot::Content(content) => Some(content),
            PageBodySlot::List(_) => None,
        }
    }

    /// Shows a back chevron in the title; clicks on the title report it.
    #[must_use]
    pub fn back_action(mut self, action: impl Into<String>) -> Self {
        self.back = Some(action.into());
        self
    }

    /// Installs the ordered screen-level action slot.
    #[must_use]
    pub fn footer_actions(mut self, actions: impl IntoIterator<Item = FooterAction>) -> Self {
        self.footer = FooterActions::new(actions);
        self
    }

    /// The Page widget, borrowing list and Content scroll state that persist
    /// between frames.
    #[must_use]
    pub fn widget_with_content_state<'a>(
        &'a self,
        list_state: &'a mut ListState,
        content_state: &'a mut ContentState,
    ) -> PageWidget<'a> {
        PageWidget {
            page: self,
            list_state,
            content_state,
            theme: PageTheme::default(),
            content_theme: ContentTheme::default(),
        }
    }

    /// Resolves the terminal rectangles used by the Page's named slots.
    ///
    /// Callers use this for mouse hit testing without duplicating the
    /// component's layout math.
    #[must_use]
    pub fn layout(&self, area: Rect) -> PageLayout {
        let tabs_height = if self.tabs.is_empty() {
            0
        } else {
            area.height.min(2)
        };
        let tabs = (tabs_height > 0).then(|| Rect::new(area.x, area.y, area.width, 1));
        let area = Rect::new(
            area.x,
            area.y.saturating_add(tabs_height),
            area.width,
            area.height.saturating_sub(tabs_height),
        );
        let footer_height = u16::from(!self.footer.is_empty() && area.height > 0);
        let content_area = Rect::new(
            area.x,
            area.y,
            area.width,
            area.height.saturating_sub(footer_height),
        );
        let footer = (footer_height > 0).then(|| {
            Rect::new(
                area.x,
                area.bottom().saturating_sub(footer_height),
                area.width,
                footer_height,
            )
        });
        let title_height = if self.title.is_empty() && self.back.is_none() && self.toolbar.is_none()
        {
            0
        } else {
            2
        };
        let [title, list] =
            Layout::vertical([Constraint::Length(title_height), Constraint::Min(0)])
                .areas(content_area);
        PageLayout {
            tabs,
            title,
            list,
            footer,
        }
    }
}

/// Borderless terminal presentation for [`Page`] and its current slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageTheme {
    pub style: Style,
    pub title: Style,
    pub item: Style,
    pub detail: Style,
    pub value: Style,
    pub accent: Style,
    pub info: Style,
    pub success: Style,
    pub warning: Style,
    pub danger: Style,
    pub empty: Style,
    pub selected: Style,
    /// Pointer hover on an unselected row; distinct from `selected`.
    pub hovered: Style,
    pub selected_item: Style,
    pub selected_detail: Style,
    pub selected_value: Style,
    pub navigation: Style,
    pub scrollbar_track: Style,
    pub scrollbar_thumb: Style,
    pub left_padding: u16,
    /// Optional inactive styling for the padding cells before row content.
    pub left_padding_style: Style,
    /// Legacy terminal rows may opt out; new List rows retain one cell.
    pub right_padding: u16,
    /// Whether a trailing value's separating cell inherits the value style.
    /// Existing rows that historically styled only glyph cells may opt out.
    pub style_value_gap: bool,
}

/// Terminal hit-test geometry for a rendered [`Page`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageLayout {
    pub tabs: Option<Rect>,
    pub title: Rect,
    pub list: Rect,
    pub footer: Option<Rect>,
}

impl PageTheme {
    #[must_use]
    pub const fn for_theme(theme: KitTheme) -> Self {
        Self {
            style: Style::new(),
            title: Style::new().fg(theme.text).add_modifier(Modifier::BOLD),
            item: Style::new().fg(theme.text),
            detail: Style::new().fg(theme.muted),
            value: Style::new().fg(theme.muted),
            accent: Style::new().fg(theme.accent),
            info: Style::new().fg(match theme.scheme {
                crate::ColorScheme::Dark => ratatui::style::Color::LightBlue,
                crate::ColorScheme::Light => ratatui::style::Color::Blue,
            }),
            success: Style::new().fg(match theme.scheme {
                crate::ColorScheme::Dark => ratatui::style::Color::LightGreen,
                crate::ColorScheme::Light => ratatui::style::Color::Green,
            }),
            warning: Style::new().fg(match theme.scheme {
                crate::ColorScheme::Dark => ratatui::style::Color::LightYellow,
                crate::ColorScheme::Light => ratatui::style::Color::Yellow,
            }),
            danger: Style::new().fg(theme.danger),
            empty: Style::new().fg(theme.subtle),
            selected: theme.selected_row,
            hovered: theme.hovered_row,
            selected_item: Style::new(),
            selected_detail: Style::new().add_modifier(Modifier::DIM),
            selected_value: Style::new(),
            navigation: Style::new().fg(theme.subtle),
            scrollbar_track: theme.scrollbar_track,
            scrollbar_thumb: theme.scrollbar_thumb,
            left_padding: SELECTABLE_LEFT_PADDING,
            left_padding_style: Style::new(),
            right_padding: 1,
            style_value_gap: true,
        }
    }

    fn tone(self, tone: ListItemTone) -> Style {
        match tone {
            ListItemTone::Default => self.item,
            ListItemTone::Muted => self.value,
            ListItemTone::Info => self.info,
            ListItemTone::Success => self.success,
            ListItemTone::Warning => self.warning,
            ListItemTone::Danger => self.danger,
        }
    }
}

impl Default for PageTheme {
    fn default() -> Self {
        Self::for_theme(KitTheme::dark())
    }
}

/// Ratatui widget for a [`List`].
pub struct ListWidget<'a> {
    list: &'a List,
    state: &'a mut ListState,
    theme: PageTheme,
}

impl ListWidget<'_> {
    #[must_use]
    pub const fn theme(mut self, theme: PageTheme) -> Self {
        self.theme = theme;
        self
    }
}

impl Widget for ListWidget<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            self.state.prepare(area, self.list.items.len());
            return;
        }
        let item_count = self.list.items.len();
        self.state.set_navigation(
            usize::from(self.list.scroll_padding),
            usize::from(self.list.page_overlap),
            self.list.page_behavior,
        );
        if let Some(selected_id) = &self.list.selected_id {
            let selected = self
                .list
                .items
                .iter()
                .position(|item| &item.id == selected_id);
            self.state.select(selected, item_count);
        }
        let uniform = self.list.row_layout == ListRowLayout::Inline;
        let heights = if uniform {
            Vec::new()
        } else {
            self.list.row_heights()
        };
        let content_rows = if uniform {
            item_count
        } else {
            heights.iter().map(|height| usize::from(*height)).sum()
        };
        let overflow = content_rows > usize::from(area.height) && area.width > 1;
        let rows_area = Rect {
            width: area.width.saturating_sub(u16::from(overflow)),
            ..area
        };
        let stacked = self.list.row_layout.is_stacked();
        if uniform {
            self.state.prepare(rows_area, item_count);
        } else {
            self.state.prepare_with_heights(rows_area, &heights);
        }

        if item_count == 0 {
            let content = SelectableRow::new(false, self.theme.selected)
                .inactive_style(self.theme.style)
                .right_padding(self.theme.right_padding)
                .paint(
                    Rect::new(rows_area.x, rows_area.y, rows_area.width, 1),
                    buffer,
                );
            buffer.set_style(
                Rect::new(
                    rows_area.x,
                    rows_area.y,
                    self.theme.left_padding.min(rows_area.width),
                    1,
                ),
                self.theme.empty,
            );
            Paragraph::new(self.list.empty_message.as_str())
                .style(self.theme.empty)
                .render(content, buffer);
        } else {
            let mut y = rows_area.y;
            let offset = self.state.offset();
            for (index, item) in self.list.items.iter().enumerate().skip(offset) {
                if y >= rows_area.bottom() {
                    break;
                }
                let height = if uniform {
                    1
                } else {
                    heights.get(index).copied().unwrap_or(1).max(1)
                }
                .min(rows_area.bottom() - y);
                render_list_item(
                    item,
                    Rect::new(rows_area.x, y, rows_area.width, height),
                    stacked,
                    self.state.selected() == Some(index),
                    self.state.pointer_phase_at(index),
                    self.theme,
                    buffer,
                );
                y = y.saturating_add(height);
            }
        }
        if overflow {
            VerticalScrollbar::new(
                content_rows,
                usize::from(rows_area.height),
                self.state.offset_row(),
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

fn render_list_item(
    item: &ListItem,
    area: Rect,
    stacked: bool,
    selected: bool,
    pointer_phase: TerminalPointerPhase,
    theme: PageTheme,
    buffer: &mut Buffer,
) {
    if area.is_empty() {
        return;
    }
    let highlighted = selected || pointer_phase != TerminalPointerPhase::Idle;
    let active_style = match pointer_phase {
        TerminalPointerPhase::Idle | TerminalPointerPhase::Hovered if selected => theme.selected,
        TerminalPointerPhase::Idle => theme.selected,
        TerminalPointerPhase::Hovered => theme.hovered,
        TerminalPointerPhase::Pressed => theme.selected.add_modifier(Modifier::BOLD),
    };
    let rows = SelectableRow::new(highlighted, active_style)
        .inactive_style(theme.style)
        .right_padding(theme.right_padding)
        .paint(area, buffer);
    if !highlighted && theme.left_padding_style != Style::new() {
        buffer.set_style(
            Rect::new(
                area.x,
                area.y,
                theme.left_padding.min(area.width),
                area.height,
            ),
            theme.left_padding_style,
        );
    }
    if rows.is_empty() {
        return;
    }
    let content = Rect { height: 1, ..rows };
    let stacked_row =
        (stacked && rows.height > 1).then(|| Rect::new(rows.x, rows.y + 1, rows.width, 1));
    let value_on_second_row = stacked_row.is_some();
    let label_style = if highlighted {
        theme.selected_item
    } else {
        theme.tone(ListItemTone::Default)
    };
    let detail_style = if highlighted {
        theme.selected_detail
    } else {
        theme.detail
    };
    let value_style = if highlighted {
        theme.selected_value
    } else {
        theme.tone(ListItemTone::Muted)
    };

    let mut left = vec![Span::styled(item.label.clone(), label_style)];
    if let Some(detail) = item.detail.as_ref().filter(|_| !value_on_second_row) {
        left.push(Span::styled("  ", detail_style));
        left.push(Span::styled(detail.clone(), detail_style));
    }

    let mut suffix = Vec::new();
    if let Some(slot) = &item.trailing {
        append_trailing_slot(&mut suffix, slot, highlighted, theme);
    }
    let suffix_width = Line::from(suffix.clone()).width();
    let value = item
        .value
        .as_deref()
        .filter(|_| !value_on_second_row)
        .filter(|value| {
            let minimum = UnicodeWidthStr::width(*value)
                .saturating_add(suffix_width)
                .saturating_add(usize::from(SELECTABLE_LEFT_PADDING))
                .saturating_add(9);
            usize::from(area.width) >= minimum
        });
    let mut right = Vec::new();
    if let Some(value) = value {
        right.push(Span::styled(value.to_owned(), value_style));
    }
    if !suffix.is_empty() {
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.extend(suffix);
    }
    let right_width = Line::from(right.clone())
        .width()
        .min(usize::from(content.width));
    let right_columns = u16::try_from(right_width).unwrap_or(content.width);
    let gap = u16::from(right_columns > 0 && right_columns < content.width);
    let [label_area, value_area] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(right_columns.saturating_add(gap)),
    ])
    .areas(content);
    Paragraph::new(Line::from(left)).render(label_area, buffer);
    if right_columns > 0 {
        let mut paragraph = Paragraph::new(Line::from(right)).alignment(Alignment::Right);
        if theme.style_value_gap && value.is_some() {
            paragraph = paragraph.style(value_style);
        }
        paragraph.render(value_area, buffer);
    }
    if let Some(second) = stacked_row {
        let mut spans = Vec::new();
        if let Some(detail) = &item.detail {
            spans.push(Span::styled(detail.clone(), detail_style));
        }
        if let Some(value) = &item.value {
            if !spans.is_empty() {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(value.clone(), value_style));
        }
        Paragraph::new(Line::from(spans)).render(second, buffer);
    }
}

fn append_trailing_slot(
    spans: &mut Vec<Span<'static>>,
    slot: &ListItemSlot,
    selected: bool,
    theme: PageTheme,
) {
    match slot {
        ListItemSlot::Status(status) => spans.push(Span::styled(
            status.symbol.clone(),
            if selected {
                theme.selected_item
            } else {
                theme.tone(status.tone)
            },
        )),
    }
}

/// Renderable Page view returned by [`Page::widget`].
pub struct PageWidget<'a> {
    page: &'a Page,
    list_state: &'a mut ListState,
    content_state: &'a mut ContentState,
    theme: PageTheme,
    content_theme: ContentTheme,
}

impl PageWidget<'_> {
    #[must_use]
    pub const fn theme(mut self, theme: PageTheme) -> Self {
        self.theme = theme;
        self
    }

    #[must_use]
    pub const fn content_theme(mut self, theme: ContentTheme) -> Self {
        self.content_theme = theme;
        self
    }
}

impl Widget for PageWidget<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        buffer.set_style(area, self.theme.style);
        let layout = self.page.layout(area);
        if let Some(tabs) = layout.tabs {
            for (tab, rect) in self.page.tab_areas(tabs) {
                let style = if tab.selected {
                    self.theme.selected.patch(self.theme.title)
                } else if self.list_state.pointer().phase(rect) != TerminalPointerPhase::Idle {
                    self.theme.hovered.patch(self.theme.item)
                } else {
                    self.theme.detail
                };
                Paragraph::new(tab.label.as_str())
                    .alignment(Alignment::Center)
                    .style(style)
                    .render(rect, buffer);
            }
        }
        let mut title_area = layout.title;
        if let Some(toolbar) = &self.page.toolbar {
            let (primary, menu) = toolbar.areas(layout.title);
            title_area.width = primary.x.saturating_sub(title_area.x);
            for (area, label, disabled) in [
                (
                    primary,
                    format!(
                        " {}{} ",
                        if toolbar.primary.busy {
                            format!("{} ", crate::spinner_glyph(self.list_state.spinner_frame()))
                        } else {
                            String::new()
                        },
                        toolbar.primary.label
                    ),
                    toolbar.primary.disabled || toolbar.primary.busy,
                ),
                (
                    menu,
                    " ▾ ".to_owned(),
                    toolbar
                        .menu
                        .as_ref()
                        .is_none_or(|menu| menu.items.iter().all(|item| item.disabled)),
                ),
            ] {
                let base = if area == primary && toolbar.primary.role == FooterActionRole::Danger {
                    self.theme.danger
                } else {
                    self.theme.item
                };
                let style = if disabled {
                    self.theme.empty
                } else {
                    match self.list_state.pointer().phase(area) {
                        TerminalPointerPhase::Idle => base,
                        TerminalPointerPhase::Hovered => base.patch(self.theme.hovered),
                        TerminalPointerPhase::Pressed => base.patch(self.theme.selected),
                    }
                };
                Paragraph::new(label).style(style).render(area, buffer);
            }
        }
        // Only the chevron takes the gray treatment: keyboard focus, hover,
        // and press paint the cells around "‹" while the title stays plain.
        let back_phase = if self.page.back.is_some() {
            self.list_state.pointer().phase(title_area)
        } else {
            TerminalPointerPhase::Idle
        };
        let back_active = back_phase != TerminalPointerPhase::Idle;
        Paragraph::new(format!(
            "{}{}{}",
            " ".repeat(usize::from(self.theme.left_padding)),
            if self.page.back.is_some() {
                "‹  "
            } else {
                ""
            },
            self.page.title
        ))
        .style(self.theme.title)
        .render(title_area, buffer);
        if back_active {
            let active_style = match back_phase {
                TerminalPointerPhase::Idle => self.theme.selected,
                TerminalPointerPhase::Hovered => self.theme.hovered,
                TerminalPointerPhase::Pressed => self.theme.selected.add_modifier(Modifier::BOLD),
            };
            let chevron_area = Rect::new(
                layout
                    .title
                    .x
                    .saturating_add(self.theme.left_padding.saturating_sub(1)),
                layout.title.y,
                3.min(layout.title.width),
                1,
            );
            buffer.set_style(chevron_area, active_style.patch(self.theme.selected_item));
        }

        match &self.page.body {
            PageBodySlot::List(list) => list
                .widget(self.list_state)
                .theme(self.theme)
                .render(layout.list, buffer),
            PageBodySlot::Content(content) => {
                content
                    .widget(self.content_state)
                    .theme(self.content_theme)
                    .render(layout.list, buffer);
            }
        }
        if let Some(footer) = layout.footer {
            self.page
                .footer
                .widget()
                .styles(
                    self.theme.style,
                    self.theme.accent.add_modifier(Modifier::BOLD),
                    self.theme.detail,
                    self.theme.danger,
                    self.theme.navigation.add_modifier(Modifier::DIM),
                )
                .pointer(self.list_state.pointer())
                .spinner_frame(self.list_state.spinner_frame())
                .interaction_styles(
                    self.theme.hovered,
                    self.theme.selected.add_modifier(Modifier::BOLD),
                )
                .render(footer, buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;

    use super::*;
    use crate::{ContentLine, ContentLineTone};

    fn row_text(buffer: &Buffer, y: u16) -> String {
        (buffer.area.x..buffer.area.right())
            .filter(|x| !matches!(buffer[(*x, y)].symbol(), "┃" | "│"))
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    fn draw_list(list: &List, state: &mut ListState, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(list.widget(state), frame.area()))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn list_right_aligns_values_and_drops_them_when_narrow() {
        let list = List::new(
            "changes",
            vec![
                ListItem::new("src", "src/lib.rs")
                    .value("modified")
                    .trailing(ListItemSlot::status(
                        StatusSymbol::new("M", "Modified").tone(ListItemTone::Warning),
                    )),
            ],
        );
        let mut state = ListState::new(Some(0));
        let wide = draw_list(&list, &mut state, 30, 1);
        let wide_text = row_text(&wide, 0);
        assert!(wide_text.starts_with("  src/lib.rs"));
        assert!(wide_text.ends_with("modified  M"));

        let mut state = ListState::new(Some(0));
        let narrow = draw_list(&list, &mut state, 19, 1);
        let narrow_text = row_text(&narrow, 0);
        assert!(narrow_text.contains("src/lib.rs"));
        assert!(!narrow_text.contains("modified"));
        assert!(narrow_text.ends_with('M'));
    }

    #[test]
    fn list_keeps_full_row_selection_insets_and_overflow_scrollbar() {
        let list = List::new(
            "files",
            (0..5)
                .map(|index| ListItem::new(format!("file-{index}"), format!("file-{index}.rs")))
                .collect(),
        );
        let mut state = ListState::new(Some(1));
        let rendered = draw_list(&list, &mut state, 24, 3);
        let selected = KitTheme::dark().selected_row.bg.unwrap();
        assert_eq!(rendered[(0, 1)].bg, selected);
        assert_eq!(rendered[(22, 1)].bg, selected);
        assert_ne!(rendered[(23, 1)].bg, selected);
        assert_eq!(rendered[(2, 1)].symbol(), "f");
        assert_ne!(rendered[(23, 0)].symbol(), " ");
        assert_eq!(state.item_at(Position::new(22, 1), 5), Some(1));
        assert_eq!(state.item_at(Position::new(23, 1), 5), None);
    }

    #[test]
    fn stacked_layout_moves_detail_and_value_beneath_the_label() {
        let items = vec![
            ListItem::new("fix", "Fix the parser")
                .detail("Ada · today")
                .value("a1b2c3d"),
            ListItem::new("docs", "Docs").value("e4f5a6b"),
        ];
        let stacked = List::new("history", items).row_layout(ListRowLayout::Stacked);
        let mut state = ListState::new(Some(0));
        let buffer = draw_list(&stacked, &mut state, 30, 5);
        assert_eq!(row_text(&buffer, 0), "  Fix the parser");
        assert_eq!(row_text(&buffer, 1), "  Ada · today  a1b2c3d");
        assert_eq!(row_text(&buffer, 2), "  Docs");
        assert_eq!(row_text(&buffer, 3), "  e4f5a6b");
        assert_eq!(state.item_area(1), Some(Rect::new(0, 2, 30, 2)));
        let selected = KitTheme::dark().selected_row.bg.unwrap();
        assert_eq!(buffer[(5, 1)].bg, selected, "selection spans both rows");
        assert_ne!(buffer[(5, 2)].bg, selected);
    }

    #[test]
    fn empty_lists_show_their_message() {
        let list = List::new("files", Vec::new()).empty_message("Working tree clean");
        let mut state = ListState::default();
        let buffer = draw_list(&list, &mut state, 30, 2);
        assert_eq!(row_text(&buffer, 0), "  Working tree clean");
    }

    #[test]
    fn page_layout_places_tabs_title_body_and_footer() {
        let page = Page::new("main", List::new("files", Vec::new()))
            .tabs([
                PageTab::new("changes", "Changes", "show-changes").selected(true),
                PageTab::new("history", "History", "show-history"),
            ])
            .footer_actions([FooterAction::new("refresh", "refresh", "refresh")]);
        let area = Rect::new(3, 2, 31, 10);
        let layout = page.layout(area);
        assert_eq!(layout.tabs, Some(Rect::new(3, 2, 31, 1)));
        assert_eq!(layout.title, Rect::new(3, 4, 31, 2));
        assert_eq!(layout.list, Rect::new(3, 6, 31, 5));
        assert_eq!(layout.footer, Some(Rect::new(3, 11, 31, 1)));
        let tabs = layout.tabs.unwrap();
        assert_eq!(
            page.tab_at(Position::new(33, 2), tabs)
                .map(|tab| tab.action.as_str()),
            Some("show-history")
        );
        assert_eq!(
            page.tab_at(Position::new(3, 2), tabs)
                .map(|tab| tab.id.as_str()),
            Some("changes")
        );
    }

    #[test]
    fn footer_actions_share_terminal_paint_keys_and_hit_geometry() {
        let page = Page::new("Usage", List::new("metrics", Vec::new())).footer_actions([
            FooterAction::new("open-alerts", "alert", "open-alerts").accelerator("a"),
            FooterAction::new("refresh", "refresh", "refresh-usage").accelerator("r"),
        ]);
        let mut list_state = ListState::default();
        let mut content_state = ContentState::new();
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    page.widget_with_content_state(&mut list_state, &mut content_state),
                    frame.area(),
                );
            })
            .unwrap();

        let rendered = terminal.backend().buffer();
        let footer = page.layout(rendered.area).footer.unwrap();
        assert!(row_text(rendered, footer.y).starts_with("  a alert  r refresh"));
        assert_eq!(
            page.footer
                .action_for_key(&KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
                .map(|action| action.action.as_str()),
            Some("refresh-usage")
        );
        assert_eq!(
            page.footer
                .action_at(Position::new(14, footer.y), footer)
                .map(|action| action.id.as_str()),
            Some("refresh")
        );
    }

    #[test]
    fn content_pages_render_title_back_chevron_and_lines() {
        let content = Content::new(
            "patch",
            "Patch",
            vec![ContentLine::new("l0", "+added").tone(ContentLineTone::Added)],
        );
        let page = Page::with_content("src/lib.rs", content).back_action("back");
        assert!(page.content().is_some());
        assert!(page.list().is_none());
        let mut list_state = ListState::default();
        let mut content_state = ContentState::new();
        let mut terminal = Terminal::new(TestBackend::new(30, 5)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    page.widget_with_content_state(&mut list_state, &mut content_state),
                    frame.area(),
                );
            })
            .unwrap();
        let rendered = terminal.backend().buffer();
        assert_eq!(row_text(rendered, 0), "  ‹  src/lib.rs");
        assert!(row_text(rendered, 2).contains("+added"));
    }
}
