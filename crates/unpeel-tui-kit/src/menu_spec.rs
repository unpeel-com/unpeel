//! A small action-menu description and its adapter to the Ratatui
//! [`crate::PopupMenu`] painter.

use ratatui::layout::Position;

use crate::{MenuItem, MenuTheme, PopupMenu};

/// One action in a [`MenuSpec`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MenuSpecItem {
    pub id: String,
    pub label: String,
    pub action: String,
    pub disabled: bool,
}

impl MenuSpecItem {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            action: action.into(),
            disabled: false,
        }
    }

    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// A bounded, labelled list of actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuSpec {
    pub label: String,
    pub items: Vec<MenuSpecItem>,
}

impl MenuSpec {
    #[must_use]
    pub fn new(label: impl Into<String>, items: impl IntoIterator<Item = MenuSpecItem>) -> Self {
        Self {
            label: label.into(),
            items: items.into_iter().collect(),
        }
    }

    /// Builds a popup anchored at a terminal cell; each row's value is the
    /// item id.
    #[must_use]
    pub fn popup(&self, anchor: Position, theme: MenuTheme) -> PopupMenu<String> {
        PopupMenu::new(
            anchor,
            self.items.iter().map(|item| {
                let row = MenuItem::new(item.label.clone(), item.id.clone());
                if item.disabled { row.disabled() } else { row }
            }),
        )
        .with_theme(theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_spec_builds_a_popup_with_disabled_items() {
        let menu = MenuSpec::new(
            "Actions",
            [
                MenuSpecItem::new("open", "Open", "open"),
                MenuSpecItem::new("disabled", "Unavailable", "disabled").disabled(true),
            ],
        );
        let popup = menu.popup(Position::new(2, 3), MenuTheme::dark());
        assert_eq!(popup.selected_value().map(String::as_str), Some("open"));
        assert_eq!(popup.items()[0].label(), "Open");
        assert!(!popup.items()[1].is_enabled());
    }
}
