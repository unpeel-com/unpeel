//! Borderless changed-file list and unified-diff detail surface.

use std::io::{self, Stdout, Write as _};
use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::{Frame, Terminal};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use unpeel_tui_kit::{
    Content, ContentEmphasis, ContentFont, ContentLine, ContentLineTone, ContentRun,
    ContentSelection, ContentState, ContentTheme, ContentTone, FooterAction,
    KeyboardEnhancementGuard, KitTheme, List, ListItem, ListItemSlot, ListItemTone, ListKeymap,
    ListNavigationAction, ListRowLayout, ListState, MenuSpec, MenuSpecItem, MenuTheme, Page,
    PageBodySlot, PageTab, PageTheme, PageToolbar, PageToolbarState, PopupMenu, StatusSymbol,
    clipboard_sequence,
};

use super::app::{App, Screen, Tab};
use super::git::{ChangedFile, DiffDocument, RemoteAction};

const AUTO_SYNC_INTERVAL: Duration = Duration::from_millis(1000);
const FILE_LIST_ID: &str = "diff-files";
const CLOSE_DIFF_ACTION: &str = "close-diff";
const REFRESH_ACTION: &str = "refresh-diffs";
const LOAD_HISTORY_ACTION: &str = "load-history";
const SHOW_CHANGES_ACTION: &str = "show-changes";
const SHOW_HISTORY_ACTION: &str = "show-history";
const COPY_PATH_ITEM: &str = "copy-path";
const COPY_REFERENCE_ITEM: &str = "copy-reference";
const COPY_LINES_ITEM: &str = "copy-lines";
const REFRESH_ITEM: &str = "refresh-diff";

pub fn run(mut app: App) -> io::Result<()> {
    let theme = KitTheme::detected();
    let mut terminal = TerminalGuard::enter()?;
    let _keyboard = KeyboardEnhancementGuard::enter()?;
    let mut rendered = RenderResult::default();
    let mut menu: Option<ContextMenu> = None;
    let mut selecting = false;
    let mut toolbar_state = PageToolbarState::default();
    let mut needs_draw = true;
    let mut last_sync = Instant::now();
    let mut pending_event = None;

    loop {
        let operation_completed = app.poll_remote_action();
        needs_draw |= operation_completed || app.remote_busy.is_some();
        let page = page_view(&app);
        if needs_draw {
            rendered = terminal.draw(&page, &app, menu.as_mut(), &mut toolbar_state, theme)?;
            app.apply_render_metrics(
                rendered.scroll_offset,
                rendered.max_scroll,
                rendered.viewport_rows,
                rendered.max_horizontal_scroll,
            );
            needs_draw = false;
        }

        if pending_event.is_none() && !event::poll(Duration::from_millis(250))? {
            // Quietly follow the working tree while the user is not
            // mid-interaction; transient Git errors are retried next tick.
            if menu.is_none()
                && !toolbar_state.is_open()
                && !selecting
                && last_sync.elapsed() >= AUTO_SYNC_INTERVAL
            {
                last_sync = Instant::now();
                if app.sync().unwrap_or(false) {
                    needs_draw = true;
                }
            }
            continue;
        }
        let event = match pending_event.take() {
            Some(event) => event,
            None => event::read()?,
        };
        if menu.is_none() && !toolbar_state.is_open() && wheel_delta(&event).is_some() {
            // Drain a burst before drawing. Clamp every tick in order so
            // excess motion at an edge cannot cancel a later direction
            // reversal.
            let batch = scroll_batch(&mut app, event, || {
                if event::poll(Duration::ZERO)? {
                    event::read().map(Some)
                } else {
                    Ok(None)
                }
            })?;
            needs_draw |= batch.changed;
            pending_event = batch.pending;
            continue;
        }
        if !matches!(event, Event::Key(key) if is_force_quit(key))
            && menu.is_none()
            && let Some(action) = toolbar_state.handle(
                &event,
                page.toolbar.as_ref(),
                rendered.title_area,
                MenuTheme::for_color_scheme(theme.scheme),
            )
        {
            if let Some((id, action)) = action
                && let Err(error) = apply_action(&mut app, &id, &action)
            {
                app.fail(error);
            }
            needs_draw = true;
            continue;
        }
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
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
                            activate_menu(open_menu, &mut app);
                            needs_draw = true;
                        }
                        _ => {}
                    }
                    continue;
                }
                if let Some(action) = page.footer.action_for_key(&key).cloned() {
                    apply_footer_action(&mut app, &action);
                    needs_draw = true;
                    continue;
                }
                if key.code == KeyCode::Esc && app.can_go_back() && !app.is_detail() {
                    app.back();
                    needs_draw = true;
                    continue;
                }
                let Some(action) =
                    action_for_key(key, app.is_detail(), app.selection_range().is_some())
                else {
                    continue;
                };
                if handle_action(&mut app, action) {
                    break;
                }
                needs_draw = true;
            }
            Event::Mouse(mouse) => {
                needs_draw |= app.pointer.track(&mouse);
                let position = Position::new(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(mut open_menu) = menu.take() {
                            if open_menu.action_index_for_mouse(&mouse).is_some() {
                                activate_menu(open_menu, &mut app);
                            }
                            needs_draw = true;
                        } else if let Some(tab) = rendered
                            .tabs_area
                            .and_then(|area| page.tab_at(position, area))
                        {
                            selecting = false;
                            if let Err(error) = apply_action(&mut app, &tab.id, &tab.action) {
                                app.fail(error);
                            }
                            needs_draw = true;
                        } else if rendered
                            .back_button
                            .is_some_and(|hit| hit.contains(position))
                        {
                            selecting = false;
                            app.back();
                            needs_draw = true;
                        } else if let Some(action) = rendered
                            .footer_area
                            .and_then(|area| page.footer.action_at(position, area))
                            .cloned()
                        {
                            selecting = false;
                            apply_footer_action(&mut app, &action);
                            needs_draw = true;
                        } else if app.is_detail() {
                            if let Some(index) = diff_line_at(&rendered, position) {
                                if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                                    app.extend_selection(index);
                                } else {
                                    app.begin_selection(index);
                                }
                                selecting = true;
                            } else {
                                app.clear_selection();
                            }
                            needs_draw = true;
                        } else if let Some(hit) = rendered
                            .hits
                            .iter()
                            .copied()
                            .find(|hit| hit.contains(position))
                        {
                            // A row click is the row's primary action: open
                            // the file diff or the commit.
                            app.select(hit.index);
                            if let Err(error) = app.open_selected() {
                                app.fail(error);
                            }
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::Down(MouseButton::Right) => {
                        selecting = false;
                        if app.is_detail() {
                            if let Some(index) = diff_line_at(&rendered, position) {
                                let covered = app
                                    .selection_range()
                                    .is_some_and(|(start, end)| index >= start && index <= end);
                                if !covered {
                                    app.begin_selection(index);
                                }
                                menu = Some(ContextMenu::new(
                                    diff_menu(),
                                    ContextTarget::Diff,
                                    position,
                                    theme,
                                ));
                                needs_draw = true;
                            } else if menu.take().is_some() {
                                needs_draw = true;
                            }
                        } else if let Some(hit) = rendered
                            .hits
                            .iter()
                            .copied()
                            .find(|hit| hit.contains(position))
                        {
                            app.select(hit.index);
                            if let Some(absolute) = app.selected_absolute_path() {
                                menu = Some(ContextMenu::new(
                                    file_menu(),
                                    ContextTarget::File(absolute),
                                    position,
                                    theme,
                                ));
                            }
                            needs_draw = true;
                        } else if menu.take().is_some() {
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if selecting && let Some(index) = diff_line_near(&rendered, position) {
                            app.extend_selection(index);
                            needs_draw = true;
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        selecting = false;
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let delta = if mouse.kind == MouseEventKind::ScrollUp {
                            -1
                        } else {
                            1
                        };
                        if let Some(open_menu) = menu.as_mut() {
                            open_menu.move_selection(delta);
                        } else {
                            app.scroll_vertical(3 * delta);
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
            Event::Resize(_, _) => {
                app.reveal_selected = true;
                needs_draw = true;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Terminal wheel reports already represent lines (including precise trackpad
/// movement converted by the terminal). Do not multiply their distance again.
fn wheel_delta(event: &Event) -> Option<isize> {
    match event {
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => Some(-1),
            MouseEventKind::ScrollDown => Some(1),
            _ => None,
        },
        _ => None,
    }
}

struct ScrollBatch {
    changed: bool,
    pending: Option<Event>,
}

fn scroll_batch(
    app: &mut App,
    first: Event,
    mut next: impl FnMut() -> io::Result<Option<Event>>,
) -> io::Result<ScrollBatch> {
    let mut result = ScrollBatch {
        changed: false,
        pending: None,
    };
    let mut event = first;
    // Bounded work keeps remote actions and redraws responsive during a long
    // gesture. Never discard a following click, key, resize, or direction change.
    for index in 0..256 {
        let Some(delta) = wheel_delta(&event) else {
            result.pending = Some(event);
            break;
        };
        if let Event::Mouse(mouse) = &event {
            result.changed |= app.pointer.track(mouse);
        }
        result.changed |= app.scroll_vertical(delta);
        if index == 255 {
            break;
        }
        let Some(queued) = next()? else {
            break;
        };
        event = queued;
    }
    Ok(result)
}

/// The Page the terminal renders for the App's current screen.
fn page_view(app: &App) -> Page {
    let page = match &app.screen {
        Screen::Files | Screen::CommitFiles => {
            let historical = app.tab == Tab::History;
            let files = app.active_files();
            let mut list = List::new(
                FILE_LIST_ID,
                files
                    .iter()
                    .enumerate()
                    .map(|(index, file)| file_list_item(file, index, historical))
                    .collect(),
            )
            .empty_message(if historical {
                "No files changed in this commit"
            } else {
                "Working tree clean"
            });
            if !files.is_empty() {
                list = list.selected(file_node_id(app.selected.min(files.len() - 1)));
            }
            let title = app
                .commit
                .as_ref()
                .map(|commit| {
                    format!(
                        "{} · {} · {} · {}",
                        commit.short_id, commit.subject, commit.author, commit.date
                    )
                })
                .unwrap_or_else(|| {
                    format!(
                        "{} · {} changed",
                        app.branch.as_deref().unwrap_or("HEAD"),
                        files.len()
                    )
                });
            let page = Page::new(page_title(app, &title), list);
            if historical {
                page.back_action(CLOSE_DIFF_ACTION)
            } else {
                page
            }
        }
        Screen::History => {
            let mut list = List::new(
                "git-history",
                app.history
                    .iter()
                    .map(|commit| {
                        ListItem::new(
                            format!("commit-{}", commit.id),
                            control_safe(&commit.subject),
                        )
                        .detail(control_safe(&format!(
                            "{} · {}",
                            commit.author, commit.date
                        )))
                        .value(&commit.short_id)
                    })
                    .collect(),
            )
            .row_layout(ListRowLayout::Stacked)
            .empty_message("No commits yet");
            if let Some(commit) = app.history.get(app.selected) {
                list = list.selected(format!("commit-{}", commit.id));
            }
            Page::new(
                page_title(
                    app,
                    &format!(
                        "{} · {} commits{}",
                        app.branch.as_deref().unwrap_or("HEAD"),
                        app.history.len(),
                        if app.has_more_history { "+" } else { "" }
                    ),
                ),
                list,
            )
        }
        Screen::Diff(document) => {
            let lines = document
                .lines
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    let mut result = diff_line(index, line);
                    if let Some(runs) = app
                        .syntax
                        .as_ref()
                        .and_then(|lines| lines.get(index))
                        .and_then(Option::as_ref)
                    {
                        // Keep the +/- marker in the change color; code uses
                        // the shared run tones and the row keeps its tint.
                        result.runs[0].text = line[..1].to_owned();
                        let mut column = 1;
                        result.runs.extend(runs.iter().cloned().map(|mut run| {
                            run.text = diff_text_at(&run.text, &mut column);
                            run
                        }));
                        result.tone = match line.as_bytes()[0] {
                            b'+' => ContentLineTone::Added,
                            b'-' => ContentLineTone::Removed,
                            _ => ContentLineTone::Default,
                        };
                    }
                    result
                })
                .collect::<Vec<_>>();
            let mut content = Content::new(
                "diff-content",
                format!("Patch for {}", document.file.list_name()),
                lines,
            )
            .wrap(false)
            .font(ContentFont::Monospace)
            .empty_message("No textual diff");
            if let Some((anchor, head)) = app.selection {
                content.selection = Some(ContentSelection::new(
                    diff_line_id(anchor),
                    diff_line_id(head),
                ));
            }
            let title = format!(
                "{}{} · +{} −{}",
                app.commit
                    .as_ref()
                    .map(|commit| format!("{} · ", commit.short_id))
                    .unwrap_or_default(),
                document.file.path().display(),
                document.additions,
                document.deletions
            );
            Page::with_content(page_title(app, &title), content).back_action(CLOSE_DIFF_ACTION)
        }
    };
    let mut actions =
        vec![FooterAction::new(REFRESH_ACTION, "refresh", REFRESH_ACTION).accelerator("r")];
    if matches!(app.screen, Screen::History) && app.has_more_history {
        actions.push(
            FooterAction::new("older-commits", "load older", LOAD_HISTORY_ACTION).accelerator("n"),
        );
    }
    page.toolbar(git_toolbar(app))
        .tabs([
            PageTab::new("changes-tab", "Changes", SHOW_CHANGES_ACTION)
                .selected(app.tab == Tab::Changes),
            PageTab::new("history-tab", "History", SHOW_HISTORY_ACTION)
                .selected(app.tab == Tab::History),
        ])
        .footer_actions(actions)
}

fn change_label(status: char) -> &'static str {
    match status {
        'A' | '?' => "added",
        'U' => "conflicted",
        'D' => "deleted",
        'R' => "renamed",
        'C' => "copied",
        'T' => "type changed",
        _ => "modified",
    }
}

fn git_toolbar(app: &App) -> PageToolbar {
    let busy = app.remote_busy.is_some();
    let primary = app.remote_busy.unwrap_or_else(|| app.remote.primary());
    let label = if busy {
        format!("{}…", primary.name())
    } else if app.remote.remote.is_none() {
        "No remote".to_owned()
    } else {
        match primary {
            RemoteAction::Pull => format!("Pull ↓{}", app.remote.behind),
            RemoteAction::Push => format!("Push ↑{}", app.remote.ahead),
            RemoteAction::Fetch => "Fetch".to_owned(),
        }
    };
    PageToolbar::new(
        FooterAction::new("git-remote-primary", label, remote_action_id(primary))
            .disabled(busy || !app.remote.allows(primary))
            .busy(busy),
    )
    .menu(MenuSpec::new(
        "Remote actions",
        [RemoteAction::Fetch, RemoteAction::Pull, RemoteAction::Push].map(|action| {
            let label = match action {
                RemoteAction::Fetch => app
                    .remote
                    .remote
                    .as_ref()
                    .map(|r| format!("Fetch {r}"))
                    .unwrap_or("Fetch — no remote".into()),
                RemoteAction::Pull if app.remote.ahead > 0 && app.remote.behind > 0 => {
                    "Pull — branches diverged".into()
                }
                RemoteAction::Pull if app.remote.upstream.is_none() => "Pull — no upstream".into(),
                RemoteAction::Push if app.remote.upstream.is_none() => "Push — no upstream".into(),
                RemoteAction::Pull => format!("Pull (fast-forward) ↓{}", app.remote.behind),
                RemoteAction::Push => format!("Push ↑{}", app.remote.ahead),
            };
            MenuSpecItem::new(
                format!("{}-menu", remote_action_id(action)),
                label,
                remote_action_id(action),
            )
            .disabled(busy || !app.remote.allows(action))
        }),
    ))
}

fn remote_action_id(action: RemoteAction) -> &'static str {
    match action {
        RemoteAction::Fetch => "git-fetch",
        RemoteAction::Pull => "git-pull",
        RemoteAction::Push => "git-push",
    }
}

fn page_title(app: &App, base: &str) -> String {
    app.notice.as_ref().map_or_else(
        || base.to_owned(),
        |notice| {
            if notice.error {
                format!("Error: {} · {base}", notice.text)
            } else {
                format!("{base} · {}", notice.text)
            }
        },
    )
}

fn diff_text(line: &str) -> String {
    diff_text_at(line, &mut 0)
}

fn diff_text_at(line: &str, column: &mut usize) -> String {
    let mut label = String::with_capacity(line.len());
    for character in line.chars() {
        if character == '\t' {
            let spaces = 4 - (*column % 4);
            label.extend(std::iter::repeat_n(' ', spaces));
            *column += spaces;
        } else if !character.is_control() {
            label.push(character);
            *column += character.width().unwrap_or(0);
        }
    }
    label
}

fn diff_line(index: usize, line: &str) -> ContentLine {
    let text = diff_text(line);
    let bytes = line.as_bytes();
    let (line_tone, run_tone, emphasis) = match bytes.first() {
        Some(b'+') if !line.starts_with("+++") => (
            ContentLineTone::Added,
            ContentTone::Success,
            ContentEmphasis::Regular,
        ),
        Some(b'-') if !line.starts_with("---") => (
            ContentLineTone::Removed,
            ContentTone::Danger,
            ContentEmphasis::Regular,
        ),
        Some(b'@') => (
            ContentLineTone::Header,
            ContentTone::Info,
            ContentEmphasis::Strong,
        ),
        _ if line.starts_with("diff ") || line.starts_with("index ") => (
            ContentLineTone::Muted,
            ContentTone::Muted,
            ContentEmphasis::Regular,
        ),
        _ => (
            ContentLineTone::Default,
            ContentTone::Default,
            ContentEmphasis::Regular,
        ),
    };
    ContentLine::styled(
        diff_line_id(index),
        vec![ContentRun::new(text).tone(run_tone).emphasis(emphasis)],
    )
    .tone(line_tone)
}

fn diff_line_id(index: usize) -> String {
    format!("diff-line-{index}")
}

fn file_menu() -> MenuSpec {
    MenuSpec::new(
        "File actions",
        [MenuSpecItem::new(
            COPY_PATH_ITEM,
            "Copy path",
            COPY_PATH_ITEM,
        )],
    )
}

fn diff_menu() -> MenuSpec {
    MenuSpec::new(
        "Diff actions",
        [
            MenuSpecItem::new(COPY_REFERENCE_ITEM, "Copy reference", COPY_REFERENCE_ITEM),
            MenuSpecItem::new(COPY_LINES_ITEM, "Copy lines", COPY_LINES_ITEM),
            MenuSpecItem::new(REFRESH_ITEM, "Refresh", REFRESH_ITEM),
        ],
    )
}

/// Applies a tab, toolbar, or footer action by its action id.
fn apply_action(app: &mut App, id: &str, action: &str) -> Result<(), String> {
    if let Some(remote_action) = [RemoteAction::Fetch, RemoteAction::Pull, RemoteAction::Push]
        .into_iter()
        .find(|operation| remote_action_id(*operation) == action)
    {
        if !git_toolbar(app).action(id, action) {
            return Err("This Git action is unavailable".into());
        }
        return app
            .start_remote_action(remote_action)
            .map_err(|error| error.to_string());
    }
    match action {
        SHOW_CHANGES_ACTION => app.switch_tab(Tab::Changes).map_err(|e| e.to_string()),
        SHOW_HISTORY_ACTION => app.switch_tab(Tab::History).map_err(|e| e.to_string()),
        LOAD_HISTORY_ACTION if matches!(app.screen, Screen::History) && app.has_more_history => {
            app.load_more_history().map_err(|e| e.to_string())
        }
        REFRESH_ACTION => app.refresh().map_err(|error| error.to_string()),
        _ => Err("This action is unavailable here".to_owned()),
    }
}

fn apply_footer_action(app: &mut App, action: &FooterAction) {
    if let Err(error) = apply_action(app, &action.id, &action.action) {
        app.fail(error);
    }
}

fn diff_line_at(rendered: &RenderResult, position: Position) -> Option<usize> {
    rendered
        .diff_hits
        .iter()
        .find(|hit| hit.contains(position))
        .map(|hit| hit.index)
}

/// Row lookup for drag extension: clamps to the first or last visible diff
/// row so dragging past the surface edges keeps growing the selection.
fn diff_line_near(rendered: &RenderResult, position: Position) -> Option<usize> {
    let first = rendered.diff_hits.first()?;
    let last = rendered.diff_hits.last()?;
    if position.y <= first.area.y {
        return Some(first.index);
    }
    if position.y >= last.area.y {
        return Some(last.index);
    }
    rendered
        .diff_hits
        .iter()
        .find(|hit| hit.area.y == position.y)
        .map(|hit| hit.index)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputAction {
    Quit,
    Activate,
    Back,
    Down,
    Up,
    First,
    Last,
    PageDown,
    PageUp,
    PanLeft,
    PanRight,
    CopyReference,
    ClearSelection,
    ChangesTab,
    HistoryTab,
    NextTab,
}

fn is_force_quit(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn action_for_key(key: KeyEvent, detail: bool, has_selection: bool) -> Option<InputAction> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    if is_force_quit(key) {
        return Some(InputAction::Quit);
    }
    if key.code == KeyCode::Esc && !detail {
        return None;
    }
    let contextual = match key.code {
        KeyCode::Char('1') if !control => Some(InputAction::ChangesTab),
        KeyCode::Char('2') if !control => Some(InputAction::HistoryTab),
        KeyCode::Tab | KeyCode::BackTab => Some(InputAction::NextTab),
        KeyCode::Char('q') if !control => Some(InputAction::Quit),
        KeyCode::Enter if detail && has_selection => Some(InputAction::CopyReference),
        KeyCode::Char('y') if detail && has_selection => Some(InputAction::CopyReference),
        KeyCode::Enter if detail => Some(InputAction::Back),
        KeyCode::Enter => Some(InputAction::Activate),
        KeyCode::Esc if detail && has_selection => Some(InputAction::ClearSelection),
        KeyCode::Esc if detail => Some(InputAction::Back),
        KeyCode::Left | KeyCode::Char('h') if detail => Some(InputAction::PanLeft),
        KeyCode::Right | KeyCode::Char('l') if detail => Some(InputAction::PanRight),
        _ => None,
    };
    contextual.or_else(|| {
        ListKeymap::new()
            .action_for_key(&key)
            .map(list_navigation_input_action)
    })
}

const fn list_navigation_input_action(action: ListNavigationAction) -> InputAction {
    match action {
        ListNavigationAction::Down => InputAction::Down,
        ListNavigationAction::Up => InputAction::Up,
        ListNavigationAction::First => InputAction::First,
        ListNavigationAction::Last => InputAction::Last,
        ListNavigationAction::PageDown => InputAction::PageDown,
        ListNavigationAction::PageUp => InputAction::PageUp,
        ListNavigationAction::Activate => InputAction::Activate,
        ListNavigationAction::Back => InputAction::Back,
    }
}

fn handle_action(app: &mut App, action: InputAction) -> bool {
    match action {
        InputAction::Quit => return true,
        InputAction::ChangesTab | InputAction::HistoryTab | InputAction::NextTab => {
            let tab = match action {
                InputAction::ChangesTab => Tab::Changes,
                InputAction::HistoryTab => Tab::History,
                _ => {
                    if app.tab == Tab::Changes {
                        Tab::History
                    } else {
                        Tab::Changes
                    }
                }
            };
            if let Err(error) = app.switch_tab(tab) {
                app.fail(error);
            }
        }
        InputAction::Activate => {
            if let Err(error) = app.open_selected() {
                app.fail(error);
            }
        }
        InputAction::Back => app.back(),
        InputAction::Down if app.is_detail() => {
            app.scroll_vertical(1);
        }
        InputAction::Down => app.move_selection(1),
        InputAction::Up if app.is_detail() => {
            app.scroll_vertical(-1);
        }
        InputAction::Up => app.move_selection(-1),
        InputAction::First => app.scroll_to_start(),
        InputAction::Last => app.scroll_to_end(),
        InputAction::PageDown if app.is_detail() => {
            app.scroll_vertical(app.viewport_rows.max(1) as isize);
        }
        InputAction::PageDown => app.page_selection(1),
        InputAction::PageUp if app.is_detail() => {
            app.scroll_vertical(-(app.viewport_rows.max(1) as isize));
        }
        InputAction::PageUp => app.page_selection(-1),
        InputAction::PanLeft => app.scroll_horizontal(-4),
        InputAction::PanRight => app.scroll_horizontal(4),
        InputAction::CopyReference => copy_reference(app),
        InputAction::ClearSelection => {
            app.clear_selection();
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ContextTarget {
    Diff,
    File(std::path::PathBuf),
}

#[derive(Debug)]
struct ContextMenu {
    popup: PopupMenu<String>,
    target: ContextTarget,
}

impl ContextMenu {
    fn new(spec: MenuSpec, target: ContextTarget, anchor: Position, theme: KitTheme) -> Self {
        Self {
            popup: spec.popup(anchor, MenuTheme::for_color_scheme(theme.scheme)),
            target,
        }
    }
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

fn activate_menu(menu: ContextMenu, app: &mut App) {
    let ContextMenu { popup, target } = menu;
    match (popup.selected_value().map(String::as_str), target) {
        (Some(COPY_REFERENCE_ITEM), ContextTarget::Diff) => copy_reference(app),
        (Some(COPY_LINES_ITEM), ContextTarget::Diff) => {
            match app.selected_diff_lines().map(|lines| lines.join("\n")) {
                Some(text) => match copy_text(&text) {
                    Ok(()) => app.notify("Diff lines copied"),
                    Err(error) => app.fail(format!("Copy failed: {error}")),
                },
                None => app.fail("No diff lines selected"),
            }
        }
        (Some(REFRESH_ITEM), ContextTarget::Diff) => {
            if let Err(error) = app.refresh() {
                app.fail(error);
            }
        }
        (Some(COPY_PATH_ITEM), ContextTarget::File(path)) => {
            match copy_text(path.to_string_lossy().as_ref()) {
                Ok(()) => app.notify("Path copied"),
                Err(error) => app.fail(format!("Copy failed: {error}")),
            }
        }
        _ => app.fail("Menu action is unavailable"),
    }
}

/// Copies a compact `path:line` (or `path:start-end`) reference for the
/// selected diff lines, prefixed with the commit id in the History tab, so it
/// can be pasted into an agent prompt.
fn copy_reference(app: &mut App) {
    let reference = match (&app.screen, app.selection_range()) {
        (Screen::Diff(document), Some(range)) => {
            let reference = selection_reference(document, range);
            app.commit
                .as_ref()
                .map(|commit| format!("{}:{reference}", commit.id))
                .unwrap_or(reference)
        }
        _ => {
            app.fail("No diff lines selected");
            return;
        }
    };
    match copy_text(&reference) {
        Ok(()) => {
            app.clear_selection();
            app.notify(format!("Copied {reference}"));
        }
        Err(error) => app.fail(format!("Copy failed: {error}")),
    }
}

/// A bare repo-relative `path:line` (or `path:start-end`) token, control-safe
/// so an odd filename byte cannot become terminal input where it is pasted.
fn selection_reference(document: &DiffDocument, range: (usize, usize)) -> String {
    let path = control_safe(document.file.path().to_string_lossy().as_ref());
    match new_file_line_span(&document.lines, range) {
        Some((first, last)) if first == last => format!("{path}:{first}"),
        Some((first, last)) => format!("{path}:{first}-{last}"),
        None => path,
    }
}

fn control_safe(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .collect()
}

/// Maps selected diff rows to the file line numbers they touch, using the
/// `+c,d` side of hunk headers. Removed lines anchor at the position the
/// deletion leaves behind. Selections outside any hunk return `None`.
fn new_file_line_span(lines: &[String], (start, end): (usize, usize)) -> Option<(usize, usize)> {
    let mut new_line: Option<usize> = None;
    let mut span: Option<(usize, usize)> = None;
    for (index, line) in lines.iter().enumerate().take(end.saturating_add(1)) {
        if line.starts_with("@@") {
            new_line = hunk_new_start(line);
            continue;
        }
        let Some(current) = new_line else {
            continue;
        };
        if line.starts_with('\\') {
            continue;
        }
        let advances = !line.starts_with('-');
        if index >= start {
            let anchor = current.max(1);
            span = Some(span.map_or((anchor, anchor), |(first, last)| {
                (first.min(anchor), last.max(anchor))
            }));
        }
        if advances {
            new_line = Some(current + 1);
        }
    }
    span
}

fn hunk_new_start(header: &str) -> Option<usize> {
    let plus = header
        .split(' ')
        .find(|part| part.starts_with('+') && part.len() > 1)?;
    plus[1..].split(',').next()?.parse().ok()
}

fn copy_text(text: &str) -> io::Result<()> {
    let sequence = clipboard_sequence(text);
    let mut stdout = io::stdout();
    stdout.write_all(sequence.as_bytes())?;
    stdout.flush()
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            let _ = terminal::disable_raw_mode();
            return Err(error);
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = match Terminal::new(backend) {
            Ok(terminal) => terminal,
            Err(error) => {
                let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
                let _ = terminal::disable_raw_mode();
                return Err(error);
            }
        };
        if let Err(error) = terminal.hide_cursor() {
            let _ = execute!(
                terminal.backend_mut(),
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
        page: &Page,
        app: &App,
        menu: Option<&mut ContextMenu>,
        toolbar: &mut PageToolbarState,
        theme: KitTheme,
    ) -> io::Result<RenderResult> {
        let mut result = RenderResult::default();
        self.terminal.draw(|frame| {
            result = render_frame(frame, page, app, menu, theme);
            toolbar.render(frame, page.toolbar.as_ref());
        })?;
        Ok(result)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RectHit {
    area: Rect,
}

impl RectHit {
    fn from_rect(area: Rect) -> Option<Self> {
        (!area.is_empty()).then_some(Self { area })
    }

    fn contains(self, position: Position) -> bool {
        self.area.contains(position)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowHit {
    index: usize,
    area: Rect,
}

impl RowHit {
    fn contains(self, position: Position) -> bool {
        self.area.contains(position)
    }
}

#[derive(Debug, Default)]
struct RenderResult {
    hits: Vec<RowHit>,
    diff_hits: Vec<RowHit>,
    back_button: Option<RectHit>,
    footer_area: Option<Rect>,
    tabs_area: Option<Rect>,
    title_area: Rect,
    scroll_offset: usize,
    max_scroll: usize,
    viewport_rows: usize,
    max_horizontal_scroll: usize,
}

/// Renders the Page and returns the terminal geometry the event loop needs
/// for hit testing and scroll clamping.
fn render_frame(
    frame: &mut Frame<'_>,
    page: &Page,
    app: &App,
    menu: Option<&mut ContextMenu>,
    theme: KitTheme,
) -> RenderResult {
    let layout = page.layout(frame.area());
    let mut list_state = match &page.body {
        PageBodySlot::List(list) => {
            let selected = list
                .selected_id
                .as_deref()
                .and_then(|id| list.items.iter().position(|item| item.id == id));
            let mut state = ListState::new(selected);
            state.set_offset(app.list_scroll, list.items.len());
            if app.reveal_selected {
                state.request_reveal();
            }
            state
        }
        _ => ListState::default(),
    };
    let mut content_state = ContentState::new();
    list_state.set_pointer(app.pointer);
    list_state.set_spinner_frame(
        (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            / 100) as usize,
    );
    content_state.set_offsets(
        u16::try_from(app.detail_scroll).unwrap_or(u16::MAX),
        u16::try_from(app.horizontal_scroll).unwrap_or(u16::MAX),
    );
    frame.render_widget(
        page.widget_with_content_state(&mut list_state, &mut content_state)
            .theme(file_list_theme(theme))
            .content_theme(ContentTheme::for_theme(theme)),
        frame.area(),
    );

    let mut result = match (&app.screen, &page.body) {
        (_, PageBodySlot::List(list)) => {
            let hits = (list_state.offset()..list.items.len())
                .map_while(|index| list_state.item_area(index).map(|area| (index, area)))
                .map(|(index, area)| RowHit { index, area })
                .collect();
            RenderResult {
                hits,
                scroll_offset: list_state.offset(),
                max_scroll: list_state.max_offset(list.items.len()),
                viewport_rows: list_state.visible_item_count(list.items.len()),
                ..RenderResult::default()
            }
        }
        (Screen::Diff(_), PageBodySlot::Content(content)) => {
            let scroll_offset = usize::from(content_state.vertical_offset());
            let viewport_rows = usize::from(content_state.viewport_rows());
            let overflow = content.lines.len() > viewport_rows && layout.list.width > 1;
            let rows_area = Rect::new(
                layout.list.x,
                layout.list.y,
                layout.list.width.saturating_sub(u16::from(overflow)),
                layout.list.height,
            );
            let diff_hits = (0..usize::from(rows_area.height))
                .filter_map(|row| {
                    let index = scroll_offset.saturating_add(row);
                    content.lines.get(index)?;
                    Some(RowHit {
                        index,
                        area: Rect::new(
                            rows_area.x,
                            rows_area
                                .y
                                .saturating_add(u16::try_from(row).unwrap_or(u16::MAX)),
                            rows_area.width,
                            1,
                        ),
                    })
                })
                .collect();
            let longest_line = content
                .lines
                .iter()
                .map(|line| UnicodeWidthStr::width(line.text().as_str()))
                .max()
                .unwrap_or(0);
            RenderResult {
                diff_hits,
                scroll_offset,
                max_scroll: usize::from(content_state.max_vertical_offset(content.lines.len())),
                viewport_rows,
                max_horizontal_scroll: longest_line.saturating_sub(usize::from(rows_area.width)),
                ..RenderResult::default()
            }
        }
        _ => RenderResult::default(),
    };
    if let Some(menu) = menu {
        menu.render(frame);
    }
    result.back_button = page
        .back
        .as_ref()
        .and_then(|_| RectHit::from_rect(layout.title));
    result.tabs_area = layout.tabs;
    result.title_area = layout.title;
    result.footer_area = layout.footer;
    result
}

fn file_node_id(index: usize) -> String {
    format!("file-{index}")
}

fn file_list_item(file: &ChangedFile, index: usize, historical: bool) -> ListItem {
    let status = file.status_symbol();
    let symbol = match status {
        'A' | '?' | 'C' => "⊞",
        'D' => "⊟",
        'R' => "→",
        'U' => "!",
        _ => "⊡",
    };
    let label = if historical {
        change_label(status).to_owned()
    } else {
        format!("{}, {}", change_label(status), file.state_label())
    };
    ListItem::new(file_node_id(index), file.list_name()).trailing(ListItemSlot::status(
        StatusSymbol::new(symbol, label).tone(status_tone(status)),
    ))
}

const fn status_tone(status: char) -> ListItemTone {
    match status {
        'A' | '?' => ListItemTone::Success,
        'D' | 'U' => ListItemTone::Danger,
        'R' | 'C' => ListItemTone::Info,
        _ => ListItemTone::Warning,
    }
}

fn file_list_theme(theme: KitTheme) -> PageTheme {
    let mut page = PageTheme::for_theme(theme);
    page.style = Style::new().fg(theme.text);
    page.item = Style::new().fg(theme.text);
    page.value = Style::new().fg(theme.muted);
    page.selected = theme.selected_row;
    page.selected_item = Style::new();
    page.selected_value = Style::new();
    page.scrollbar_track = theme.scrollbar_track;
    page.scrollbar_thumb = theme.scrollbar_thumb;
    page
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    use super::*;

    fn buffer_line(buffer: &Buffer, row: u16) -> String {
        (buffer.area.x..buffer.area.right())
            .map(|column| buffer[(column, row)].symbol())
            .collect::<String>()
    }

    fn document() -> DiffDocument {
        DiffDocument {
            file: ChangedFile::fixture("src/ui.rs", ' ', 'M'),
            lines: vec![
                "diff --git a/src/ui.rs b/src/ui.rs".into(),
                "@@ -1 +1 @@".into(),
                "-old".into(),
                "+new".into(),
            ],
            additions: 1,
            deletions: 1,
        }
    }

    fn file_app() -> (tempfile::TempDir, App) {
        let directory = tempfile::tempdir().unwrap();
        for arguments in [
            vec!["init", "-b", "main"],
            vec!["config", "user.name", "Unpeel Tests"],
            vec!["config", "user.email", "tests@unpeel.local"],
        ] {
            let output = Command::new("git")
                .arg("-C")
                .arg(directory.path())
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success());
        }
        for name in ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"] {
            std::fs::write(directory.path().join(name), format!("// {name}\n")).unwrap();
        }
        let repository = crate::git::Repository::discover(directory.path()).unwrap();
        let app = App::new(repository).unwrap();
        assert_eq!(app.files.len(), 5);
        (directory, app)
    }

    fn render(
        app: &App,
        width: u16,
        height: u16,
        theme: KitTheme,
    ) -> (Terminal<TestBackend>, RenderResult) {
        let page = page_view(app);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut rendered = RenderResult::default();
        terminal
            .draw(|frame| rendered = render_frame(frame, &page, app, None, theme))
            .unwrap();
        (terminal, rendered)
    }

    fn wheel(kind: MouseEventKind) -> Event {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 10,
            row: 8,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn scroll_bursts_clamp_each_tick_and_reverse_immediately_at_both_edges() {
        let (_directory, mut app) = file_app();
        app.apply_render_metrics(3, 3, 2, 0);
        let down = wheel(MouseEventKind::ScrollDown);
        let up = wheel(MouseEventKind::ScrollUp);
        let mut events = std::iter::repeat_n(down.clone(), 200).chain([up.clone()]);
        let result = scroll_batch(&mut app, down.clone(), || Ok(events.next())).unwrap();
        assert!(result.changed);
        assert!(result.pending.is_none());
        assert_eq!(
            app.list_scroll, 2,
            "one upward tick must move immediately after overscrolling"
        );
        assert!(!app.reveal_selected);

        app.apply_render_metrics(0, 3, 2, 0);
        let mut events = std::iter::repeat_n(up.clone(), 200).chain([down.clone()]);
        scroll_batch(&mut app, up, || Ok(events.next())).unwrap();
        assert_eq!(
            app.list_scroll, 1,
            "one downward tick must move immediately at the top"
        );

        app.screen = Screen::Diff(document());
        app.apply_render_metrics(3, 3, 1, 0);
        let mut events =
            std::iter::repeat_n(down.clone(), 200).chain([wheel(MouseEventKind::ScrollUp)]);
        scroll_batch(&mut app, down, || Ok(events.next())).unwrap();
        assert_eq!(app.detail_scroll, 2);
    }

    #[test]
    fn scroll_batches_preserve_following_input_and_bound_work_without_losing_ticks() {
        let (_directory, mut app) = file_app();
        app.apply_render_metrics(0, 1000, 2, 0);
        let down = wheel(MouseEventKind::ScrollDown);
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut queued = std::iter::repeat_n(down.clone(), 300).chain([enter.clone()]);
        let first = scroll_batch(&mut app, down, || Ok(queued.next())).unwrap();
        assert!(first.pending.is_none());
        assert_eq!(app.list_scroll, 256);
        let next = queued.next().unwrap();
        let second = scroll_batch(&mut app, next, || Ok(queued.next())).unwrap();
        assert_eq!(app.list_scroll, 301);
        assert_eq!(second.pending, Some(enter));
        assert!(queued.next().is_none());
    }

    #[test]
    fn live_diff_keeps_syntax_tints_tabs_and_cached_tokens() {
        let (directory, mut app) = file_app();
        let source = "fn greet() {\n\tlet name = \"Hello\"; // comment\n}\n";
        std::fs::write(directory.path().join("a.rs"), source).unwrap();
        app.open_selected().unwrap();
        let cached = app.syntax.as_ref().unwrap().as_ptr();
        let page = page_view(&app);
        let content = page.content().unwrap();
        let line = content
            .lines
            .iter()
            .find(|line| line.text().contains("let name"))
            .unwrap();
        assert_eq!(line.text(), "+   let name = \"Hello\"; // comment");
        assert!(line.runs.iter().any(|run| run.tone == ContentTone::Success));
        assert!(line.runs.iter().any(|run| run.tone == ContentTone::Accent));
        assert!(line.runs.iter().any(|run| run.tone == ContentTone::Muted));
        for theme in [KitTheme::dark(), KitTheme::light()] {
            let (terminal, _) = render(&app, 70, 20, theme);
            let buffer = terminal.backend().buffer();
            let row = (0..20)
                .find(|row| buffer_line(buffer, *row).contains("let name"))
                .unwrap();
            let text = buffer_line(buffer, row);
            let keyword = text.find("let").unwrap() as u16;
            let identifier = text.find("name").unwrap() as u16;
            assert_ne!(buffer[(keyword, row)].fg, buffer[(identifier, row)].fg);
            assert!(
                (0..70).all(|x| buffer[(x, row)].bg
                    == ContentTheme::for_theme(theme).added_line.bg.unwrap())
            );
        }
        app.detail_scroll = 1;
        assert!(!app.sync().unwrap());
        assert_eq!(cached, app.syntax.as_ref().unwrap().as_ptr());
        std::fs::write(directory.path().join("a.rs"), "fn updated() {}\n").unwrap();
        assert!(app.sync().unwrap());
        assert!(
            page_view(&app)
                .content()
                .unwrap()
                .lines
                .iter()
                .any(|line| line.text().contains("updated"))
        );
    }

    #[test]
    fn scrolling_without_a_model_change_keeps_the_page() {
        let (_directory, mut app) = file_app();
        app.apply_render_metrics(0, 3, 2, 0);
        let before = page_view(&app);
        assert!(app.scroll_vertical(1));
        assert_eq!(page_view(&app), before);
        app.apply_render_metrics(3, 3, 2, 0);
        assert!(
            !app.scroll_vertical(1),
            "scrolling beyond the edge must not request another frame"
        );
        assert!(app.scroll_vertical(-1));
        assert_eq!(app.list_scroll, 2);
    }

    #[test]
    fn tabs_render_and_route_history_through_the_same_actions() {
        let (directory, mut app) = file_app();
        for args in [vec!["add", "."], vec!["commit", "-m", "Initial files"]] {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(directory.path())
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        apply_action(&mut app, "history-tab", SHOW_HISTORY_ACTION).unwrap();
        let page = page_view(&app);
        assert!(page.tabs[1].selected);
        for (width, height) in [(1, 1), (16, 4), (32, 10), (80, 20)] {
            let (terminal, rendered) = render(&app, width, height, KitTheme::dark());
            assert_eq!(
                rendered.title_area,
                page.layout(Rect::new(0, 0, width, height)).title
            );
            if width >= 32 {
                assert!(buffer_line(terminal.backend().buffer(), 0).contains("Changes"));
                assert!(buffer_line(terminal.backend().buffer(), 0).contains("History"));
                let tabs = rendered.tabs_area.unwrap();
                assert_eq!(
                    page.tab_at(Position::new(width - 1, 0), tabs)
                        .unwrap()
                        .action,
                    SHOW_HISTORY_ACTION
                );
                assert_eq!(rendered.hits.len(), 1);
            }
        }
        handle_action(&mut app, InputAction::Activate);
        assert!(matches!(app.screen, Screen::CommitFiles));
        let files = page_view(&app);
        assert!(
            matches!(&files.list().unwrap().items[0].trailing, Some(ListItemSlot::Status(status)) if status.label == "added")
        );
        handle_action(&mut app, InputAction::Activate);
        assert!(app.is_detail());
        handle_action(&mut app, InputAction::Back);
        assert!(matches!(app.screen, Screen::CommitFiles));
        handle_action(&mut app, InputAction::Back);
        assert!(matches!(app.screen, Screen::History));
        apply_action(&mut app, "changes-tab", SHOW_CHANGES_ACTION).unwrap();
        assert_eq!(app.tab, Tab::Changes);
        assert!(apply_action(&mut app, "x", "not-an-action").is_err());
    }

    #[test]
    fn escape_is_back_in_detail_and_does_not_exit_the_list() {
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(action_for_key(escape, true, false), Some(InputAction::Back));
        assert_eq!(action_for_key(escape, false, false), None);
    }

    #[test]
    fn selection_keys_copy_and_clear_instead_of_leaving() {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let copy = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(
            action_for_key(enter, true, true),
            Some(InputAction::CopyReference)
        );
        assert_eq!(action_for_key(enter, true, false), Some(InputAction::Back));
        assert_eq!(
            action_for_key(escape, true, true),
            Some(InputAction::ClearSelection)
        );
        assert_eq!(
            action_for_key(copy, true, true),
            Some(InputAction::CopyReference)
        );
        assert_eq!(action_for_key(copy, true, false), None);
    }

    #[test]
    fn key_sequence_uses_the_shared_clamped_list_navigation() {
        let (_directory, mut app) = file_app();
        app.viewport_rows = 3;
        let mut outcomes = Vec::new();
        for code in [
            KeyCode::Up,
            KeyCode::Char('k'),
            KeyCode::Down,
            KeyCode::Char('j'),
            KeyCode::End,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::PageDown,
        ] {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            let action = action_for_key(key, false, false).expect("shared list action");
            assert!(!handle_action(&mut app, action));
            outcomes.push(app.selected);
        }
        assert_eq!(outcomes, vec![0, 0, 1, 2, 4, 4, 0, 2]);
    }

    #[test]
    fn file_list_carries_status_slots_selection_and_footer() {
        let (_directory, mut app) = file_app();
        let page = page_view(&app);
        assert_eq!(page.list().unwrap().id, FILE_LIST_ID);
        assert_eq!(page.list().unwrap().selected_id.as_deref(), Some("file-0"));
        assert_eq!(page.footer.actions[0].id, REFRESH_ACTION);
        assert_eq!(page.footer.actions[0].accelerator.as_deref(), Some("r"));
        assert!(matches!(
            page.list().unwrap().items[0].trailing,
            Some(ListItemSlot::Status(_))
        ));
        app.select(3);
        assert_eq!(
            page_view(&app).list().unwrap().selected_id.as_deref(),
            Some("file-3")
        );
    }

    #[test]
    fn diff_detail_carries_the_complete_styled_patch() {
        let (_directory, mut app) = file_app();
        let mut document = document();
        document
            .lines
            .extend((0..20_050).map(|index| format!(" context line {index}")));
        app.screen = Screen::Diff(document);
        let page = page_view(&app);
        assert_eq!(page.back.as_deref(), Some(CLOSE_DIFF_ACTION));
        let content = page.content().expect("Content detail body");
        assert_eq!(content.lines.len(), 20_054);
        assert_eq!(content.lines[2].tone, ContentLineTone::Removed);
        assert_eq!(content.lines[3].tone, ContentLineTone::Added);

        app.begin_selection(1);
        app.extend_selection(3);
        let selection = page_view(&app)
            .content()
            .unwrap()
            .selection
            .clone()
            .unwrap();
        assert_eq!(selection.anchor_id, "diff-line-1");
        assert_eq!(selection.head_id, "diff-line-3");

        app.notify("Diff lines copied");
        assert!(page_view(&app).title.ends_with(" · Diff lines copied"));
    }

    #[test]
    fn file_rows_render_full_width_and_report_hits() {
        let theme = KitTheme::dark();
        let (_directory, app) = file_app();
        let (terminal, rendered) = render(&app, 48, 10, theme);
        let buffer = terminal.backend().buffer();
        let row = rendered.hits[0].area.y;
        assert!(buffer_line(buffer, row).contains("a.rs"));
        assert_eq!(buffer[(47, row)].bg, theme.selected_row.bg.unwrap());
        assert_eq!(rendered.hits[0].area.width, 48);
        assert_eq!(rendered.hits.len(), 5);
    }

    #[test]
    fn diff_rows_report_hits_below_the_title() {
        let (_directory, mut app) = file_app();
        app.screen = Screen::Diff(document());
        app.begin_selection(2);
        app.extend_selection(3);
        let theme = KitTheme::dark();
        let (terminal, rendered) = render(&app, 44, 12, theme);
        assert_eq!(rendered.diff_hits.len(), 4);
        assert_eq!(rendered.diff_hits[0].index, 0);
        let selected_row = rendered.diff_hits[2].area.y;
        assert!(buffer_line(terminal.backend().buffer(), selected_row).contains("-old"));
        assert!(rendered.back_button.is_some());
    }

    #[test]
    fn drag_lookup_clamps_to_the_visible_diff_rows() {
        let rendered = RenderResult {
            diff_hits: vec![
                RowHit {
                    index: 5,
                    area: Rect::new(0, 4, 40, 1),
                },
                RowHit {
                    index: 6,
                    area: Rect::new(0, 5, 40, 1),
                },
            ],
            ..RenderResult::default()
        };
        assert_eq!(diff_line_near(&rendered, Position::new(3, 0)), Some(5));
        assert_eq!(diff_line_near(&rendered, Position::new(39, 5)), Some(6));
        assert_eq!(diff_line_near(&rendered, Position::new(0, 11)), Some(6));
        assert_eq!(diff_line_at(&rendered, Position::new(0, 11)), None);
    }

    #[test]
    fn selection_references_carry_the_relative_path_and_file_line_numbers() {
        let document = document();
        // "-old" and "+new" both anchor at line 1 of the new file.
        assert_eq!(selection_reference(&document, (2, 3)), "src/ui.rs:1");
        // A selection covering only headers falls back to the bare path.
        assert_eq!(selection_reference(&document, (0, 0)), "src/ui.rs");
    }

    #[test]
    fn diff_rows_map_to_new_file_line_spans_per_hunk() {
        let lines: Vec<String> = [
            "diff --git a/x b/x",
            "@@ -10,3 +12,4 @@ fn demo()",
            " context",   // line 12
            "-removed",   // anchors at 13
            "+added",     // line 13
            "+added-two", // line 14
            " context",   // line 15
            "@@ -30,2 +33,2 @@",
            " context", // line 33
            "\\ No newline at end of file",
            " context", // line 34
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        assert_eq!(new_file_line_span(&lines, (2, 2)), Some((12, 12)));
        assert_eq!(new_file_line_span(&lines, (3, 5)), Some((13, 14)));
        assert_eq!(new_file_line_span(&lines, (2, 6)), Some((12, 15)));
        assert_eq!(new_file_line_span(&lines, (8, 10)), Some((33, 34)));
        assert_eq!(new_file_line_span(&lines, (0, 0)), None);
        assert_eq!(hunk_new_start("@@ -10,3 +12,4 @@ fn demo()"), Some(12));
        assert_eq!(hunk_new_start("@@ -1 +1 @@"), Some(1));
    }

    #[test]
    fn context_menus_list_the_copy_actions() {
        let anchor = Position::new(4, 4);
        let theme = KitTheme::dark();
        let diff = ContextMenu::new(diff_menu(), ContextTarget::Diff, anchor, theme);
        assert_eq!(
            diff.items()
                .iter()
                .map(|item| item.label())
                .collect::<Vec<_>>(),
            ["Copy reference", "Copy lines", "Refresh"]
        );
        let file = ContextMenu::new(
            file_menu(),
            ContextTarget::File("/repo/a.rs".into()),
            anchor,
            theme,
        );
        assert_eq!(file.items().len(), 1);
        assert_eq!(file.items()[0].value(), COPY_PATH_ITEM);
    }

    #[test]
    fn tiny_surfaces_do_not_panic() {
        let (_directory, mut app) = file_app();
        let _ = render(&app, 1, 1, KitTheme::dark());
        app.screen = Screen::Diff(document());
        app.begin_selection(0);
        let _ = render(&app, 1, 1, KitTheme::dark());
        let _ = render(&app, 3, 2, KitTheme::light());
    }
}
