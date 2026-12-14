use std::io::{self, Stdout, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Position;
use ratatui::{Frame, Terminal};
use unpeel_tui_kit::{
    DoubleClickTracker, Explorer, ExplorerEvent, ExplorerInput, ExplorerTheme, FooterAction,
    KeyboardEnhancementGuard, KitTheme, MenuSpec, MenuSpecItem, MenuTheme, PopupMenu, Tree,
    TreeState, TreeTheme, clipboard_sequence,
};

use super::preview::{PreviewModal, horizontal_step};

const PREVIEW_ITEM: &str = "preview";
const COPY_PATH_ITEM: &str = "copy-path";
const REFRESH_ACTION: &str = "refresh-files";
const TOGGLE_HIDDEN_ACTION: &str = "toggle-hidden-files";

pub fn run(mut explorer: Explorer) -> io::Result<()> {
    let theme = KitTheme::detected();
    explorer.set_theme(ExplorerTheme::for_theme(theme));
    let mut terminal = TerminalGuard::enter()?;
    let _keyboard = KeyboardEnhancementGuard::enter()?;
    let mut menu: Option<ContextMenu> = None;
    let mut preview: Option<PreviewModal> = None;
    let mut clicks = DoubleClickTracker::new();
    let mut status: Option<Status> = None;
    let mut needs_draw = true;
    let mut tree_state = TreeState::default();

    loop {
        let tree = tree_view(&mut explorer, status.as_ref());
        if needs_draw {
            terminal.draw(
                &tree,
                preview.as_mut(),
                &mut explorer,
                &mut tree_state,
                menu.as_mut(),
                theme,
            )?;
            needs_draw = false;
        }
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                clicks.reset();
                if is_force_quit(key) {
                    break;
                }
                if menu.is_some() {
                    match key.code {
                        KeyCode::Esc => {
                            menu = None;
                            needs_draw = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            menu.as_mut().expect("menu is open").move_selection(-1);
                            needs_draw = true;
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            menu.as_mut().expect("menu is open").move_selection(1);
                            needs_draw = true;
                        }
                        KeyCode::Enter | KeyCode::Char(' ') => {
                            let open_menu = menu.take().expect("menu is open");
                            let (next_status, modal) = activate_menu(open_menu);
                            status = next_status;
                            if modal.is_some() {
                                preview = modal;
                            }
                            needs_draw = true;
                        }
                        _ => {}
                    }
                    continue;
                }
                // While a preview is open every key belongs to the modal:
                // nothing leaks into the filter, and selection stays frozen.
                if let Some(modal) = preview.as_mut() {
                    let handled = match key.code {
                        KeyCode::Esc => {
                            preview = None;
                            true
                        }
                        KeyCode::Char('q') if key.modifiers.is_empty() => {
                            preview = None;
                            true
                        }
                        KeyCode::Up => {
                            modal.scroll_vertical(-1);
                            true
                        }
                        KeyCode::Down => {
                            modal.scroll_vertical(1);
                            true
                        }
                        KeyCode::PageUp => {
                            modal.scroll_page(-1);
                            true
                        }
                        KeyCode::PageDown => {
                            modal.scroll_page(1);
                            true
                        }
                        KeyCode::Left => {
                            modal.scroll_horizontal(-horizontal_step());
                            true
                        }
                        KeyCode::Right => {
                            modal.scroll_horizontal(horizontal_step());
                            true
                        }
                        KeyCode::Home => {
                            modal.go_home();
                            true
                        }
                        KeyCode::End => {
                            modal.go_end();
                            true
                        }
                        _ => false,
                    };
                    if handled {
                        needs_draw = true;
                    }
                    continue;
                }
                // Ctrl-P previews the selected file without leaving the
                // tree. Plain `p` still goes to the filter.
                if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL {
                    match selected_file_path(&explorer) {
                        Some(path) => {
                            let (next_status, modal) = open_preview(&path);
                            status = next_status;
                            if modal.is_some() {
                                preview = modal;
                            }
                        }
                        None => status = Some(Status::message("Select a file to preview")),
                    }
                    needs_draw = true;
                    continue;
                }
                if let Some(action) = tree.footer.action_for_key(&key).cloned() {
                    status = apply_footer_action(&mut explorer, &action);
                    needs_draw = true;
                    continue;
                }
                let Some(input) = explorer.input_for_key(&key) else {
                    continue;
                };
                let (next_status, modal) = handle_explorer(&mut explorer, input);
                status = next_status;
                if modal.is_some() {
                    preview = modal;
                }
                needs_draw = true;
            }
            Event::Mouse(mouse) => {
                // While a preview is open the tree behind is frozen: clicks
                // never move selection or focus, the wheel scrolls the modal.
                if let Some(modal) = preview.as_mut() {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => {
                            modal.scroll_vertical(-1);
                            needs_draw = true;
                        }
                        MouseEventKind::ScrollDown => {
                            modal.scroll_vertical(1);
                            needs_draw = true;
                        }
                        _ => clicks.reset(),
                    }
                    continue;
                }
                needs_draw |= tree_state.track_mouse(&mouse);
                let position = Position::new(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Right) => {
                        clicks.reset();
                        let target = tree_state.item_id_at(position).map(str::to_owned);
                        if let Some((target, path)) = target.and_then(|target| {
                            explorer
                                .path_for_item(&target)
                                .map(|path| (target, path.to_path_buf()))
                        }) {
                            explorer.set_filter_focused(false);
                            let _ = explorer.select_item(&target);
                            menu = Some(context_menu(path, &file_menu(), position, theme));
                            needs_draw = true;
                        } else if menu.take().is_some() {
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(mut open_menu) = menu.take() {
                            clicks.reset();
                            if open_menu.action_index_for_mouse(&mouse).is_some() {
                                let (next_status, modal) = activate_menu(open_menu);
                                status = next_status;
                                if modal.is_some() {
                                    preview = modal;
                                }
                            }
                            needs_draw = true;
                        } else if let Some(action) =
                            tree_state.footer_action_at(&tree, position).cloned()
                        {
                            clicks.reset();
                            status = apply_footer_action(&mut explorer, &action);
                            needs_draw = true;
                        } else if explorer.filter_area().contains(position) {
                            clicks.reset();
                            explorer.filter_mouse_down(
                                position,
                                mouse.modifiers.contains(KeyModifiers::SHIFT),
                            );
                            status = None;
                            needs_draw = true;
                        } else if let Some(activate) =
                            explorer_click_at(&mut explorer, &tree_state, position, &mut clicks)
                        {
                            if activate {
                                let (next_status, modal) =
                                    handle_explorer(&mut explorer, ExplorerInput::Open);
                                status = next_status;
                                if modal.is_some() {
                                    preview = modal;
                                }
                            }
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if explorer.filter_dragging() {
                            explorer.filter_mouse_drag(position);
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if explorer.filter_mouse_up() {
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        clicks.reset();
                        let up = mouse.kind == MouseEventKind::ScrollUp;
                        if let Some(open_menu) = menu.as_mut() {
                            open_menu.move_selection(if up { -1 } else { 1 });
                        } else {
                            let input = if up {
                                ExplorerInput::Up
                            } else {
                                ExplorerInput::Down
                            };
                            status = handle_explorer(&mut explorer, input).0;
                        }
                        needs_draw = true;
                    }
                    MouseEventKind::Moved => {
                        if menu
                            .as_mut()
                            .is_some_and(|open_menu| open_menu.hover_at(position))
                        {
                            needs_draw = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Paste(text) if menu.is_none() && preview.is_none() => {
                clicks.reset();
                status = status_for_event(explorer.insert_filter_text(text), &explorer);
                needs_draw = true;
            }
            Event::Resize(_, _) => {
                clicks.reset();
                needs_draw = true;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The Tree the terminal renders for the Explorer's current folder.
fn tree_view(explorer: &mut Explorer, status: Option<&Status>) -> Tree {
    let mut tree = explorer.tree_view("Files").footer_actions([
        FooterAction::new(REFRESH_ACTION, "refresh", REFRESH_ACTION).accelerator("ctrl+r"),
        FooterAction::new(
            TOGGLE_HIDDEN_ACTION,
            if explorer.show_hidden() {
                "hide hidden"
            } else {
                "show hidden"
            },
            TOGGLE_HIDDEN_ACTION,
        )
        .accelerator("ctrl+h"),
    ]);
    // Only transient status text needs a location row; otherwise files start
    // right below the filter.
    tree.location = match status {
        Some(status) => format!(
            "{}{}",
            if status.error { "Error: " } else { "" },
            status.message
        ),
        None => String::new(),
    };
    tree
}

fn file_menu() -> MenuSpec {
    MenuSpec::new(
        "File actions",
        [
            MenuSpecItem::new(PREVIEW_ITEM, "Preview", PREVIEW_ITEM),
            MenuSpecItem::new(COPY_PATH_ITEM, "Copy path", COPY_PATH_ITEM),
        ],
    )
}

fn preview_error(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::InvalidInput {
        error.to_string()
    } else {
        format!("Preview failed: {error}")
    }
}

fn open_preview(path: &Path) -> (Option<Status>, Option<PreviewModal>) {
    // Opening the modal is the feedback; no footer status is needed.
    match PreviewModal::open(path) {
        Ok(modal) => (None, Some(modal)),
        Err(error) => (Some(Status::error(preview_error(&error))), None),
    }
}

fn apply_footer_action(explorer: &mut Explorer, action: &FooterAction) -> Option<Status> {
    let input = match action.action.as_str() {
        REFRESH_ACTION => ExplorerInput::Refresh,
        TOGGLE_HIDDEN_ACTION => ExplorerInput::ToggleHidden,
        _ => return Some(Status::error("Unknown action")),
    };
    match explorer.handle(input) {
        Ok(event) => status_for_event(event, explorer),
        Err(error) => Some(Status::error(error.to_string())),
    }
}

fn explorer_click_at(
    explorer: &mut Explorer,
    tree_state: &TreeState,
    position: Position,
    clicks: &mut DoubleClickTracker<PathBuf>,
) -> Option<bool> {
    let Some(target) = tree_state.item_id_at(position).map(str::to_owned) else {
        clicks.reset();
        return None;
    };
    let Some(path) = explorer.path_for_item(&target).map(Path::to_path_buf) else {
        clicks.reset();
        return None;
    };
    explorer.set_filter_focused(false);
    let activate = clicks.click(path);
    let _ = explorer.select_item(&target);
    Some(activate)
}

#[derive(Debug)]
struct ContextMenu {
    popup: PopupMenu<String>,
    path: PathBuf,
}

impl Deref for ContextMenu {
    type Target = PopupMenu<String>;

    fn deref(&self) -> &Self::Target {
        &self.popup
    }
}

impl DerefMut for ContextMenu {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.popup
    }
}

fn context_menu(path: PathBuf, spec: &MenuSpec, anchor: Position, theme: KitTheme) -> ContextMenu {
    ContextMenu {
        popup: spec.popup(anchor, MenuTheme::for_color_scheme(theme.scheme)),
        path,
    }
}

fn is_force_quit(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn activate_menu(menu: ContextMenu) -> (Option<Status>, Option<PreviewModal>) {
    let ContextMenu { popup, path } = menu;
    match popup.selected_value().map(String::as_str) {
        Some(PREVIEW_ITEM) => open_preview(&path),
        Some(COPY_PATH_ITEM) => match copy_path(&path) {
            Ok(()) => (Some(Status::message("Path copied")), None),
            Err(error) => (Some(Status::error(format!("Copy failed: {error}"))), None),
        },
        Some(_) => (Some(Status::error("Unknown menu action")), None),
        None => (Some(Status::error("No menu action selected")), None),
    }
}

fn copy_path(path: &Path) -> io::Result<()> {
    let sequence = clipboard_sequence(path.to_string_lossy().as_ref());
    let mut stdout = io::stdout();
    stdout.write_all(sequence.as_bytes())?;
    stdout.flush()
}

#[derive(Debug)]
struct Status {
    message: String,
    error: bool,
}

impl Status {
    fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            error: false,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            error: true,
        }
    }
}

fn status_for_event(event: ExplorerEvent, explorer: &Explorer) -> Option<Status> {
    match event {
        ExplorerEvent::Refreshed => Some(Status::message(if explorer.show_hidden() {
            "Hidden files shown"
        } else {
            "Folder refreshed"
        })),
        ExplorerEvent::FilterChanged => Some(Status::message(if explorer.filter().is_empty() {
            format!("Showing all {} items", explorer.total_count())
        } else {
            format!(
                "{} of {} items match",
                explorer.match_count(),
                explorer.total_count()
            )
        })),
        ExplorerEvent::FileActivated(_)
        | ExplorerEvent::None
        | ExplorerEvent::SelectionChanged
        | ExplorerEvent::DirectoryChanged(_)
        | ExplorerEvent::FilterFocusChanged => None,
    }
}

/// Applies one Explorer input. Activating a file (Enter or double-click)
/// opens the preview modal.
fn handle_explorer(
    explorer: &mut Explorer,
    input: ExplorerInput,
) -> (Option<Status>, Option<PreviewModal>) {
    match explorer.handle(input) {
        Ok(ExplorerEvent::FileActivated(path)) => open_preview(&path),
        Ok(event) => (status_for_event(event, explorer), None),
        Err(error) => (Some(Status::error(error.to_string())), None),
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen) {
            let _ = terminal::disable_raw_mode();
            return Err(error);
        }
        if let Err(error) = execute!(stdout, EnableMouseCapture, EnableBracketedPaste) {
            let _ = execute!(
                stdout,
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = terminal::disable_raw_mode();
            return Err(error);
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = match Terminal::new(backend) {
            Ok(terminal) => terminal,
            Err(error) => {
                let _ = execute!(
                    io::stdout(),
                    DisableBracketedPaste,
                    DisableMouseCapture,
                    LeaveAlternateScreen
                );
                let _ = terminal::disable_raw_mode();
                return Err(error);
            }
        };
        if let Err(error) = terminal.hide_cursor() {
            let _ = execute!(
                terminal.backend_mut(),
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = terminal::disable_raw_mode();
            return Err(error);
        }
        Ok(Self { terminal })
    }

    fn draw(
        &mut self,
        tree: &Tree,
        preview: Option<&mut PreviewModal>,
        explorer: &mut Explorer,
        tree_state: &mut TreeState,
        menu: Option<&mut ContextMenu>,
        theme: KitTheme,
    ) -> io::Result<()> {
        self.terminal.draw(|frame| {
            render_frame(frame, tree, preview, explorer, tree_state, menu, theme);
        })?;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn render_frame(
    frame: &mut Frame<'_>,
    tree: &Tree,
    preview: Option<&mut PreviewModal>,
    explorer: &mut Explorer,
    tree_state: &mut TreeState,
    menu: Option<&mut ContextMenu>,
    theme: KitTheme,
) {
    let menu_open = menu.is_some();
    let preview_open = preview.is_some();
    frame.render_widget(
        tree.widget_with_filter(tree_state, explorer.filter_input_mut())
            .theme(TreeTheme::for_theme(theme)),
        frame.area(),
    );
    if let Some(menu) = menu {
        menu.render(frame);
    }
    // The modal owns the focused frame; the filter cursor stays hidden until
    // it closes.
    if let Some(modal) = preview {
        modal.render(frame, theme);
    }
    if !menu_open
        && !preview_open
        && let Some(position) = explorer.filter_cursor_position()
    {
        frame.set_cursor_position(position);
    }
}

/// The selected file, if the selection is previewable. Directories and the
/// parent row never reach the modal; the loader rejects them as well.
fn selected_file_path(explorer: &Explorer) -> Option<PathBuf> {
    explorer
        .selected()
        .filter(|entry| !entry.is_directory())
        .map(|entry| entry.path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    use super::*;

    fn render(
        explorer: &mut Explorer,
        state: &mut TreeState,
        preview: Option<&mut PreviewModal>,
        menu: Option<&mut ContextMenu>,
        theme: KitTheme,
        size: (u16, u16),
    ) -> Terminal<TestBackend> {
        let tree = tree_view(explorer, None);
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        terminal
            .draw(|frame| render_frame(frame, &tree, preview, explorer, state, menu, theme))
            .unwrap();
        terminal
    }

    #[test]
    fn keys_map_to_backend_neutral_explorer_actions() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("folder")).unwrap();
        std::fs::write(directory.path().join("note.md"), "hello").unwrap();
        let mut explorer = Explorer::scoped(directory.path()).unwrap();
        explorer.set_selected_index(1);
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
            Some(ExplorerInput::Open)
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Some(ExplorerInput::Parent)
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL)),
            Some(ExplorerInput::ToggleHidden)
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
            Some(ExplorerInput::PageDown)
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(ExplorerInput::Parent)
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(ExplorerInput::FilterCharacter('q'))
        );
        explorer.set_filter_focused(true);
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            Some(ExplorerInput::FilterBackspace)
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::ALT | KeyModifiers::SHIFT
            )),
            Some(ExplorerInput::FilterLeft {
                extend: true,
                word: true,
            })
        );
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT)),
            Some(ExplorerInput::FilterHome { extend: true })
        );
        explorer.set_filter_focused(false);
        explorer.set_selected_index(0);
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(ExplorerInput::FocusFilter)
        );
        explorer.set_selected_index(1);
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(ExplorerInput::Up)
        );
        explorer.set_filter_focused(true);
        assert_eq!(
            explorer.input_for_key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Some(ExplorerInput::BlurFilter)
        );
    }

    #[test]
    fn renders_the_tree_below_the_filter_without_the_root_path() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("folder")).unwrap();
        std::fs::write(directory.path().join("file.txt"), "hello").unwrap();
        let theme = KitTheme::dark();
        let mut explorer = Explorer::scoped(directory.path())
            .unwrap()
            .with_theme(ExplorerTheme::for_theme(theme));
        let mut state = TreeState::default();
        let terminal = render(&mut explorer, &mut state, None, None, theme, (50, 12));

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(49, 0)].bg, Color::Reset);
        // With no status text, the selected folder follows the filter.
        assert_eq!(buffer[(49, 1)].bg, theme.selected_row.bg.unwrap());
        assert_eq!(state.rows_area().y, 1);
        let row = |y| (0..50).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(1).contains("folder/"));
        let root = directory.path().to_string_lossy().into_owned();
        assert!(!row(0).contains(&root) && !row(1).contains(&root));
    }

    #[test]
    fn tree_lists_entries_with_footer_accelerators_and_status_location() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("folder")).unwrap();
        std::fs::write(directory.path().join("note.md"), "hello").unwrap();
        let mut explorer = Explorer::scoped(directory.path()).unwrap();
        let tree = tree_view(&mut explorer, None);
        assert_eq!(tree.label, "Files");
        assert!(tree.filter.is_some());
        assert_eq!(tree.items.len(), 2);
        assert_eq!(
            tree.footer
                .actions
                .iter()
                .map(|action| (action.id.as_str(), action.accelerator.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                (REFRESH_ACTION, Some("ctrl+r")),
                (TOGGLE_HIDDEN_ACTION, Some("ctrl+h")),
            ]
        );
        let status = Status::error("Could not open entry");
        let tree = tree_view(&mut explorer, Some(&status));
        assert_eq!(tree.location, "Error: Could not open entry");
    }

    #[test]
    fn context_menu_uses_full_width_selection() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("file.txt"), "hello").unwrap();
        let theme = KitTheme::light();
        let mut explorer = Explorer::scoped(directory.path())
            .unwrap()
            .with_theme(ExplorerTheme::for_theme(theme));
        let path = directory.path().join("file.txt");
        let mut menu = context_menu(path, &file_menu(), Position::new(4, 4), theme);
        let mut state = TreeState::default();
        let terminal = render(
            &mut explorer,
            &mut state,
            None,
            Some(&mut menu),
            theme,
            (40, 12),
        );

        assert_eq!(menu.items().len(), 2);
        let items_area = menu.items_area();
        let buffer = terminal.backend().buffer();
        assert_eq!(
            buffer[(items_area.right() - 1, items_area.y)].bg,
            theme.selected_row.bg.unwrap()
        );
        assert_eq!(buffer[(items_area.x, items_area.y)].symbol(), "P");
        assert_eq!(buffer[(items_area.x + 1, items_area.y)].symbol(), "r");
    }

    #[test]
    fn activating_a_file_opens_the_preview() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("note.md"), "hello preview").unwrap();
        let mut explorer = Explorer::scoped(directory.path()).unwrap();
        let (status, modal) = handle_explorer(&mut explorer, ExplorerInput::Open);
        assert!(status.is_none());
        assert!(modal.is_some());
    }

    #[test]
    fn preview_on_directory_reports_an_error() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("folder")).unwrap();
        let explorer = Explorer::scoped(directory.path()).unwrap();
        // The only row is a folder, so no file is selected for preview.
        assert!(selected_file_path(&explorer).is_none());
        let folder = std::fs::canonicalize(directory.path().join("folder")).unwrap();
        let (status, modal) = open_preview(&folder);
        assert!(modal.is_none());
        assert!(status.is_some());
    }

    #[test]
    fn preview_modal_renders_centered_and_keeps_tree_backdrop() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("note.md"), "hello preview").unwrap();
        let theme = KitTheme::dark();
        let mut explorer = Explorer::scoped(directory.path())
            .unwrap()
            .with_theme(ExplorerTheme::for_theme(theme));
        let path = directory.path().join("note.md");
        let mut modal = PreviewModal::open(&path).unwrap();
        let mut state = TreeState::default();
        let terminal = render(
            &mut explorer,
            &mut state,
            Some(&mut modal),
            None,
            theme,
            (50, 20),
        );

        // 80% of 50x20, centered.
        assert_eq!(
            crate::preview::preview_rect(Rect::new(0, 0, 50, 20)),
            Rect::new(5, 2, 40, 16)
        );
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(5, 2)].symbol(), "┌");
        let border_row = (0..50).map(|x| buffer[(x, 2)].symbol()).collect::<String>();
        assert!(
            border_row.contains("note.md"),
            "modal names the file:\n{border_row}"
        );
        let body = (3..18)
            .map(|y| (6..44).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            body.contains("hello preview"),
            "modal shows content:\n{body}"
        );
        // Selection stays on the file while the modal is open.
        assert_eq!(
            selected_file_path(&explorer).unwrap(),
            std::fs::canonicalize(&path).unwrap()
        );
    }

    #[test]
    fn double_clicking_a_folder_row_enters_it() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let folder = std::fs::canonicalize(folder).unwrap();
        let mut explorer = Explorer::scoped(directory.path()).unwrap();
        let mut state = TreeState::default();
        let _ = render(
            &mut explorer,
            &mut state,
            None,
            None,
            KitTheme::dark(),
            (40, 10),
        );

        let position = (state.rows_area().y..state.rows_area().bottom())
            .map(|y| Position::new(state.rows_area().x, y))
            .find(|position| {
                state
                    .item_id_at(*position)
                    .is_some_and(|id| explorer.path_for_item(id) == Some(folder.as_path()))
            })
            .expect("folder row");
        let mut clicks = DoubleClickTracker::new();

        assert_eq!(
            explorer_click_at(&mut explorer, &state, position, &mut clicks),
            Some(false)
        );
        assert_eq!(explorer.selected().unwrap().path(), folder);
        assert_eq!(
            explorer_click_at(&mut explorer, &state, position, &mut clicks),
            Some(true)
        );
        assert_eq!(
            explorer.handle(ExplorerInput::Open).unwrap(),
            ExplorerEvent::DirectoryChanged(folder.clone())
        );
        assert_eq!(explorer.cwd(), folder);
    }
}
