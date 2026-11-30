mod prs;

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use zellij_tile::prelude::*;

use prs::{parse, truncate, Pr, Tab, Tone, QUERY};

/// Context keys of `run_command`; results come back asynchronously with the same context.
const COMMAND: &str = "command";
const TAB: &str = "tab";
const SEARCH: &str = "search";
const OPEN: &str = "open";

const DEFAULT_SIZE_PERCENT: usize = 80;
const DEFAULT_REFRESH_SECONDS: f64 = 300.0;
const MIN_TITLE_WIDTH: usize = 12;

/// A floating pane `percent` wide and high, centred on the screen.
fn centered(percent: usize) -> Option<FloatingPaneCoordinates> {
    let offset = format!("{}%", (100 - percent) / 2);
    let size = format!("{percent}%");
    FloatingPaneCoordinates::new(Some(offset.clone()), Some(offset), Some(size.clone()), Some(size), None, None)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Last non-empty line of a command's output, for one-line error messages.
fn last_line(output: &str) -> &str {
    output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim()
}

#[derive(Default)]
struct TabState {
    prs: Option<Vec<Pr>>,
    error: Option<String>,
    loading: bool,
    fetched_at: Option<i64>,
    selected: usize,
    /// First PR shown, for scrolling.
    offset: usize,
}

struct State {
    /// Logins whose PRs are left out (e.g. a CI user that opens PRs), compared case-insensitively.
    ignore_authors: Vec<String>,
    /// Width and height of the floating pane, in percent of the screen; `None` leaves Zellij's.
    size: Option<usize>,
    refresh_seconds: f64,
    /// Command that opens a URL in the browser.
    open_command: String,

    permissions_granted: bool,
    me: String,
    tab: Tab,
    tabs: [TabState; 3],
    notice: Option<String>,
    /// Theme colours of the last `ModeUpdate`. Zellij applies them when the plugin prints, so
    /// the plugin has to print again when they change.
    colors: Option<Styling>,
    /// Rows of the table body at the last render, for mouse clicks and page sizes.
    body_top: usize,
    body_height: usize,
    /// Columns of each tab's ribbon at the last render, for mouse clicks.
    tab_spans: Vec<(usize, usize)>,
    /// From `Visible` events; `None` until the first one.
    visible: Option<bool>,
    /// The pane is sized once; after that it stays where the user puts it.
    sized: bool,
}

impl Default for State {
    fn default() -> Self {
        State {
            ignore_authors: vec![],
            size: Some(DEFAULT_SIZE_PERCENT),
            refresh_seconds: DEFAULT_REFRESH_SECONDS,
            open_command: "open".to_owned(),
            permissions_granted: false,
            me: String::new(),
            tab: Tab::Authored,
            tabs: Default::default(),
            notice: None,
            colors: None,
            body_top: 0,
            body_height: 0,
            tab_spans: vec![],
            visible: None,
            sized: false,
        }
    }
}

register_plugin!(State);

impl ZellijPlugin for State {
    fn load(&mut self, configuration: BTreeMap<String, String>) {
        let setting = |key: &str| configuration.get(key).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        self.ignore_authors = setting("ignore_authors")
            .map(|v| v.split(',').map(|a| a.trim().to_owned()).filter(|a| !a.is_empty()).collect())
            .unwrap_or_default();
        self.size = match setting("size").as_deref() {
            None => Some(DEFAULT_SIZE_PERCENT),
            Some("default") => None,
            Some(size) => match size.trim_end_matches('%').trim().parse::<usize>() {
                Ok(percent) if (10..=100).contains(&percent) => Some(percent),
                _ => {
                    self.notice = Some(format!("Ignoring size {size:?}: use 10 to 100, or \"default\""));
                    Some(DEFAULT_SIZE_PERCENT)
                },
            },
        };
        if let Some(seconds) = setting("refresh") {
            match seconds.parse::<f64>() {
                Ok(s) if s >= 0.0 => self.refresh_seconds = s,
                _ => self.notice = Some(format!("Ignoring refresh {seconds:?}: use seconds, 0 turns it off")),
            }
        }
        if let Some(command) = setting("open_command") {
            self.open_command = command;
        }
        if let Some(tab) = setting("tab") {
            match Tab::from_name(&tab) {
                Some(tab) => self.tab = tab,
                None => self.notice = Some(format!("Ignoring tab {tab:?}: use Authored, Assigned or ReviewRequested")),
            }
        }

        request_permission(&[
            PermissionType::ReadApplicationState,
            PermissionType::ChangeApplicationState,
            PermissionType::RunCommands,
        ]);
        subscribe(&[
            EventType::PermissionRequestResult,
            EventType::RunCommandResult,
            EventType::Key,
            EventType::Mouse,
            EventType::Timer,
            EventType::ModeUpdate,
            EventType::Visible,
        ]);
    }

    fn update(&mut self, event: Event) -> bool {
        match event {
            Event::PermissionRequestResult(PermissionStatus::Granted) => {
                self.permissions_granted = true;
                let plugin_id = get_plugin_ids().plugin_id;
                rename_plugin_pane(plugin_id, "Pull requests");
                if self.visible != Some(false) {
                    self.resize();
                }
                self.fetch_all();
                if self.refresh_seconds > 0.0 {
                    set_timeout(self.refresh_seconds);
                }
                true
            },
            Event::PermissionRequestResult(PermissionStatus::Denied) => {
                self.notice = Some("The plugin needs its permissions to work.".to_owned());
                true
            },
            Event::RunCommandResult(exit_code, stdout, stderr, context) => {
                self.handle_command_result(exit_code, &stdout, &stderr, &context);
                true
            },
            Event::Timer(_) => {
                self.fetch_all();
                set_timeout(self.refresh_seconds);
                true
            },
            // Started from load_plugins, the plugin has no floating pane to size until it is
            // first shown.
            Event::Visible(visible) => {
                self.visible = Some(visible);
                if visible {
                    self.resize();
                }
                false
            },
            Event::ModeUpdate(mode_info) => {
                let colors = Some(mode_info.style.colors);
                let changed = self.colors != colors;
                self.colors = colors;
                changed
            },
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            _ => false,
        }
    }

    fn render(&mut self, rows: usize, cols: usize) {
        let width = cols.saturating_sub(2);
        self.render_tabs(width);

        let help = "←/→ tab · ↑/↓ move · enter open · r refresh · q close";
        print_text_with_coordinates(Text::from(help).dim_all(), 1, rows.saturating_sub(1), Some(width), None);
        if let Some(notice) = &self.notice {
            print_text_with_coordinates(Text::from(notice).color_all(1), 1, rows.saturating_sub(2), Some(width), None);
        }

        // Tabs, a blank line and the table header above; the notice and help line below.
        self.body_top = 3;
        self.body_height = rows.saturating_sub(self.body_top + 2);

        let tab = &self.tabs[self.tab.index()];
        let message = match (&tab.prs, &tab.error, tab.loading) {
            (_, Some(error), _) => Some(Text::from(error).error_color_all()),
            (None, None, true) => Some(Text::from("Loading pull requests…")),
            (None, None, false) => Some(Text::from("Not loaded yet.")),
            (Some(prs), None, _) if prs.is_empty() => Some(Text::from("No open pull requests.").dim_all()),
            _ => None,
        };
        match message {
            Some(message) => print_text_with_coordinates(message, 1, 2, Some(width), None),
            None => self.render_table(width),
        }
    }
}

impl State {
    /// LaunchOrFocusPlugin cannot size a floating pane, so the plugin sizes itself, once.
    fn resize(&mut self) {
        if !self.permissions_granted || self.sized {
            return;
        }
        self.sized = true;
        if let Some(coordinates) = self.size.and_then(centered) {
            change_floating_panes_coordinates(vec![(PaneId::Plugin(get_plugin_ids().plugin_id), coordinates)]);
        }
    }

    // ---- fetching ----

    fn fetch_all(&mut self) {
        if !self.permissions_granted {
            return;
        }
        for tab in Tab::ALL {
            self.fetch(tab);
        }
    }

    fn fetch(&mut self, tab: Tab) {
        let state = &mut self.tabs[tab.index()];
        if state.loading {
            return;
        }
        state.loading = true;
        let query = format!("query={QUERY}");
        let search = format!("q={}", tab.search());
        let context = BTreeMap::from([(COMMAND.to_owned(), SEARCH.to_owned()), (TAB.to_owned(), format!("{tab:?}"))]);
        run_command(&["gh", "api", "graphql", "-f", &query, "-f", &search], context);
    }

    fn handle_command_result(
        &mut self,
        exit_code: Option<i32>,
        stdout: &[u8],
        stderr: &[u8],
        context: &BTreeMap<String, String>,
    ) {
        let stdout = String::from_utf8_lossy(stdout);
        let stderr = String::from_utf8_lossy(stderr);
        match context.get(COMMAND).map(String::as_str) {
            Some(SEARCH) => {
                let Some(tab) = context.get(TAB).and_then(|t| Tab::from_name(t)) else {
                    return;
                };
                let state = &mut self.tabs[tab.index()];
                state.loading = false;
                if exit_code != Some(0) {
                    let reason = last_line(&stderr);
                    state.error = Some(if reason.is_empty() {
                        format!("gh failed (exit code {exit_code:?}). Is gh installed and logged in?")
                    } else {
                        format!("gh: {reason}")
                    });
                    return;
                }
                match parse(&stdout, &self.ignore_authors) {
                    Ok((me, prs)) => {
                        self.me = me;
                        let state = &mut self.tabs[tab.index()];
                        // Keep the selection on the same PR when it is still listed.
                        let selected_url = state.prs.as_ref().and_then(|p| p.get(state.selected)).map(|p| p.url.clone());
                        state.selected = selected_url
                            .and_then(|url| prs.iter().position(|p| p.url == url))
                            .unwrap_or(0);
                        state.prs = Some(prs);
                        state.error = None;
                        state.fetched_at = Some(now());
                    },
                    Err(error) => self.tabs[tab.index()].error = Some(error),
                }
            },
            Some(OPEN) if exit_code != Some(0) => {
                self.notice = Some(format!("Could not open the PR: {}", last_line(&stderr)));
            },
            _ => {},
        }
    }

    // ---- rendering ----

    fn render_tabs(&mut self, width: usize) {
        self.tab_spans.clear();
        let mut x = 1;
        for tab in Tab::ALL {
            let state = &self.tabs[tab.index()];
            let label = match &state.prs {
                Some(prs) => format!("{} {}", tab.title(), prs.len()),
                None => tab.title().to_owned(),
            };
            // A ribbon is its text with a padding cell and a separator arrow on each side.
            let ribbon_width = label.chars().count() + 4;
            let text = if tab == self.tab { Text::from(&label).selected() } else { Text::from(&label) };
            print_ribbon_with_coordinates(text, x, 0, None, None);
            self.tab_spans.push((x, x + ribbon_width));
            x += ribbon_width;
        }

        let state = &self.tabs[self.tab.index()];
        let status = if state.loading {
            "refreshing…".to_owned()
        } else if let Some(at) = state.fetched_at {
            format!("updated {}", prs::age(now() - at).replace("now", "just now"))
        } else {
            String::new()
        };
        let status_width = status.chars().count();
        if !status.is_empty() && x + status_width + 2 <= width {
            print_text_with_coordinates(Text::from(&status).dim_all(), width + 1 - status_width, 0, None, None);
        }
    }

    fn render_table(&mut self, width: usize) {
        let show_author = self.tab != Tab::Authored;
        let now = now();
        let me = self.me.clone();
        let body_height = self.body_height.max(1);
        let state = &mut self.tabs[self.tab.index()];
        let Some(prs) = &state.prs else { return };

        state.selected = state.selected.min(prs.len().saturating_sub(1));
        if state.selected < state.offset {
            state.offset = state.selected;
        } else if state.selected >= state.offset + body_height {
            state.offset = state.selected + 1 - body_height;
        }
        let visible = &prs[state.offset..(state.offset + body_height).min(prs.len())];

        // Cells per row except the title, which gets the width that is left.
        let rows: Vec<(String, Option<String>, [(String, Tone); 3], String)> = visible
            .iter()
            .map(|pr| {
                (
                    pr.reference(),
                    show_author.then(|| pr.author.clone()),
                    [pr.review_cell(), pr.ci_cell(), pr.merge_cell()],
                    pr.last_action_cell(&me, now),
                )
            })
            .collect();
        let column_width = |header: &str, cell: &dyn Fn(&(String, Option<String>, [(String, Tone); 3], String)) -> usize| {
            rows.iter().map(cell).max().unwrap_or(0).max(header.chars().count())
        };
        let mut fixed = column_width("PR", &|r| r.0.chars().count())
            + column_width("Review", &|r| r.2[0].0.chars().count())
            + column_width("CI", &|r| r.2[1].0.chars().count())
            + column_width("Merge", &|r| r.2[2].0.chars().count())
            + column_width("Last action", &|r| r.3.chars().count());
        let mut columns = 6;
        if show_author {
            fixed += column_width("Author", &|r| r.1.as_deref().map_or(0, |a| a.chars().count()));
            columns += 1;
        }
        // Zellij reserves a space after every column, the last one too, and drops a column that
        // doesn't fit whole; one more cell of slack keeps the last column clear of the edge.
        let title_width = width.saturating_sub(fixed + columns + 1).max(MIN_TITLE_WIDTH);

        let mut header = vec!["PR", "Title"];
        if show_author {
            header.push("Author");
        }
        header.extend(["Review", "CI", "Merge", "Last action"]);
        let mut table = Table::new().add_row(header);

        for (i, (pr, (reference, author, status, last_action))) in visible.iter().zip(rows).enumerate() {
            let selected = state.offset + i == state.selected;
            let style = |text: Text| if selected { text.selected() } else { text };
            let mut row = vec![
                style(Text::from(&reference).link_all(pr.url.clone())),
                style(Text::from(truncate(&pr.title, title_width))),
            ];
            if let Some(author) = author {
                row.push(style(Text::from(author)));
            }
            for (text, tone) in status {
                let text = Text::from(text);
                row.push(style(match tone {
                    Tone::Good => text.success_color_all(),
                    Tone::Bad => text.error_color_all(),
                    Tone::Waiting => text.color_all(0),
                    Tone::Plain => text,
                }));
            }
            row.push(style(Text::from(last_action).dim_all()));
            table = table.add_styled_row(row);
        }
        print_table_with_coordinates(table, 1, 2, Some(width), Some(body_height + 1));
    }

    // ---- input ----

    fn current_prs(&self) -> &[Pr] {
        self.tabs[self.tab.index()].prs.as_deref().unwrap_or(&[])
    }

    fn switch_tab(&mut self, tab: Tab) -> bool {
        let changed = self.tab != tab;
        self.tab = tab;
        changed
    }

    fn step_tab(&mut self, forward: bool) -> bool {
        let i = self.tab.index();
        let next = if forward { (i + 1) % 3 } else { (i + 2) % 3 };
        self.switch_tab(Tab::ALL[next])
    }

    fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.current_prs().len();
        if len == 0 {
            return false;
        }
        let state = &mut self.tabs[self.tab.index()];
        let next = (state.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        let changed = next != state.selected;
        state.selected = next;
        changed
    }

    fn open_selected(&mut self) -> bool {
        let state = &self.tabs[self.tab.index()];
        let Some(pr) = state.prs.as_ref().and_then(|p| p.get(state.selected)) else {
            return false;
        };
        let context = BTreeMap::from([(COMMAND.to_owned(), OPEN.to_owned())]);
        run_command(&[&self.open_command, &pr.url], context);
        false
    }

    fn handle_key(&mut self, key: KeyWithModifier) -> bool {
        let page = self.body_height.max(1) as isize;
        if key.is_key_with_shift_modifier(BareKey::Tab) {
            return self.step_tab(false);
        }
        if !key.has_no_modifiers() {
            return false;
        }
        self.notice = None;
        match key.bare_key {
            BareKey::Esc | BareKey::Char('q') => {
                hide_self();
                false
            },
            BareKey::Tab | BareKey::Right | BareKey::Char('l') => self.step_tab(true),
            BareKey::Left | BareKey::Char('h') => self.step_tab(false),
            BareKey::Char('1') => self.switch_tab(Tab::Authored),
            BareKey::Char('2') => self.switch_tab(Tab::Assigned),
            BareKey::Char('3') => self.switch_tab(Tab::ReviewRequested),
            BareKey::Down | BareKey::Char('j') => self.move_selection(1),
            BareKey::Up | BareKey::Char('k') => self.move_selection(-1),
            BareKey::PageDown => self.move_selection(page),
            BareKey::PageUp => self.move_selection(-page),
            BareKey::Home | BareKey::Char('g') => self.move_selection(isize::MIN / 2),
            BareKey::End | BareKey::Char('G') => self.move_selection(isize::MAX / 2),
            BareKey::Enter | BareKey::Char('o') => self.open_selected(),
            BareKey::Char('r') => {
                self.fetch_all();
                true
            },
            _ => true,
        }
    }

    fn handle_mouse(&mut self, mouse: Mouse) -> bool {
        match mouse {
            Mouse::ScrollDown(_) => self.move_selection(1),
            Mouse::ScrollUp(_) => self.move_selection(-1),
            Mouse::LeftClick(line, column) => {
                let (line, column) = (line.max(0) as usize, column);
                if line == 0 {
                    let hit = self.tab_spans.iter().position(|(start, end)| (*start..*end).contains(&column));
                    return hit.map_or(false, |i| self.switch_tab(Tab::ALL[i]));
                }
                if line < self.body_top || line >= self.body_top + self.body_height {
                    return false;
                }
                let state = &self.tabs[self.tab.index()];
                let index = state.offset + line - self.body_top;
                if index >= self.current_prs().len() {
                    return false;
                }
                if index == state.selected {
                    // A click on the selected row opens it.
                    return self.open_selected();
                }
                self.tabs[self.tab.index()].selected = index;
                true
            },
            _ => false,
        }
    }
}
