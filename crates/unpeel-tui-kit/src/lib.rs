//! Small Ratatui component kit shared by the `unpeel files` and
//! `unpeel changes` terminal tools: themes, lists, pages, tabs, a toolbar,
//! popup menus, a scoped file explorer, scrollable content, and pointer
//! helpers. Everything renders in an ordinary terminal; nothing here talks to
//! an Unpeel Host.

#![deny(unsafe_code)]

mod click;
mod clipboard;
mod components;
mod content;
mod explorer;
mod input;
mod keyboard;
mod list_navigation;
mod menu;
mod menu_spec;
mod page_toolbar;
mod path;
mod pointer;
mod scrollbar;
mod selectable;
mod spinner;
mod theme;
mod tree;

pub use click::*;
pub use clipboard::*;
pub use components::*;
pub use content::*;
pub use explorer::*;
pub use input::*;
pub use keyboard::*;
pub use list_navigation::*;
pub use menu::*;
pub use menu_spec::*;
pub use page_toolbar::*;
pub use path::*;
pub use pointer::*;
pub use scrollbar::*;
pub use selectable::*;
pub use spinner::*;
pub use theme::*;
pub use tree::*;
