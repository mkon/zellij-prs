mod cache;
mod prs;

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use zellij_tile::prelude::*;

use prs::{MergeMethod, Pr, QUERY, Tab, Tone, fill, fit_widths, parse, truncate, truncate_keeping};

/// Context keys of `run_command`; results come back asynchronously with the same context.
const COMMAND: &str = "command";
const TAB: &str = "tab";
const SEARCH: &str = "search";
const OPEN: &str = "open";
const ACTION: &str = "action";
/// A built-in command that changes the PR, so the lists are fetched again after it.
const CHANGE: &str = "change";
const LABEL: &str = "label";
const REFERENCE: &str = "reference";

/// Keys the plugin uses itself; `command_<key>` can't take them.
const RESERVED_KEYS: &str = "qrouMhjklgG123";

/// A command run for the selected PR on a key, from `command_<key>` and `label_<key>`.
struct Action {
    key: char,
    command: String,
    label: String,
}

const DEFAULT_SIZE_PERCENT: usize = 80;
const DEFAULT_REFRESH_SECONDS: i64 = 300;
/// How often the cache is checked for another session's results and for staleness.
const POLL_SECONDS: f64 = 30.0;
const MIN_TITLE_WIDTH: usize = 12;
/// Narrowest the PR, author and last-action columns get when the pane is too narrow for all.
const MIN_REFERENCE_WIDTH: usize = 12;
const MIN_AUTHOR_WIDTH: usize = 8;
const MIN_ACTION_WIDTH: usize = 16;

/// A table row's cells except the title: reference, author, review/CI/merge status, last action.
type Row = (String, Option<String>, [(String, Tone); 3], String);

/// A floating pane centred on the screen, `width` and `height` in percent of it; `None` keeps
/// Zellij's size in that direction.
fn centered(width: Option<usize>, height: Option<usize>) -> Option<FloatingPaneCoordinates> {
    if width.is_none() && height.is_none() {
        return None;
    }
    let offset = |percent: Option<usize>| percent.map(|p| format!("{}%", (100 - p) / 2));
    let size = |percent: Option<usize>| percent.map(|p| format!("{p}%"));
    FloatingPaneCoordinates::new(offset(width), offset(height), size(width), size(height), None, None)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Last non-empty line of a command's output, for one-line error messages.
fn last_line(output: &str) -> &str {
    output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim()
}

type Geometry = (usize, usize, usize, usize);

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
    width: Option<usize>,
    height: Option<usize>,
    /// Age at which cached results are fetched again; 0 fetches only on `r`.
    refresh_seconds: i64,
    /// Command that opens a URL in the browser.
    open_command: String,
    actions: Vec<Action>,
    /// Merge methods in order of preference; the first one the repository allows is used.
    merge_methods: Vec<MergeMethod>,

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
    /// Whether the pane was floating and visible at the last `PaneUpdate`.
    shown: bool,
    /// Where the pane was at the last `PaneUpdate` while shown, and where it was when it was
    /// last hidden: x, y, columns, rows.
    geometry: Option<Geometry>,
    placement: Option<Geometry>,
}

impl Default for State {
    fn default() -> Self {
        State {
            ignore_authors: vec![],
            width: Some(DEFAULT_SIZE_PERCENT),
            height: Some(DEFAULT_SIZE_PERCENT),
            refresh_seconds: DEFAULT_REFRESH_SECONDS,
            open_command: "open".to_owned(),
            actions: vec![],
            merge_methods: MergeMethod::ALL.to_vec(),
            permissions_granted: false,
            me: String::new(),
            tab: Tab::Authored,
            tabs: Default::default(),
            notice: None,
            colors: None,
            body_top: 0,
            body_height: 0,
            tab_spans: vec![],
            shown: false,
            geometry: None,
            placement: None,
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
        let mut percent = |key: &str, default: Option<usize>| match setting(key).as_deref() {
            None => default,
            Some("default") => None,
            Some(value) => match value.trim_end_matches('%').trim().parse::<usize>() {
                Ok(percent) if (10..=100).contains(&percent) => Some(percent),
                _ => {
                    self.notice = Some(format!("Ignoring {key} {value:?}: use 10 to 100, or \"default\""));
                    default
                }
            },
        };
        let size = percent("size", Some(DEFAULT_SIZE_PERCENT));
        self.width = percent("width", size);
        self.height = percent("height", size);
        if let Some(seconds) = setting("refresh") {
            match seconds.parse::<i64>() {
                Ok(s) if s >= 0 => self.refresh_seconds = s,
                _ => self.notice = Some(format!("Ignoring refresh {seconds:?}: use seconds, 0 turns it off")),
            }
        }
        if let Some(command) = setting("open_command") {
            self.open_command = command;
        }
        if let Some(methods) = setting("merge_methods") {
            match MergeMethod::parse_list(&methods) {
                Ok(methods) => self.merge_methods = methods,
                Err(name) => {
                    self.notice =
                        Some(format!("Ignoring merge_methods: {name:?} is not one of squash, merge and rebase"));
                }
            }
        }
        for (key, command) in &configuration {
            let Some(name) = key.strip_prefix("command_") else { continue };
            let mut chars = name.chars();
            let (Some(key), None) = (chars.next(), chars.next()) else {
                self.notice = Some(format!("Ignoring command_{name}: use one character after command_"));
                continue;
            };
            if RESERVED_KEYS.contains(key) {
                self.notice = Some(format!("Ignoring command_{key}: {key} is one of the plugin's own keys"));
                continue;
            }
            let label = setting(&format!("label_{key}")).unwrap_or_else(|| command.clone());
            self.actions.push(Action { key, command: command.clone(), label });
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
            EventType::PaneUpdate,
        ]);
        // Reading /cache needs no permission, so the lists show before anything is fetched.
        self.load_cache();
        set_timeout(POLL_SECONDS);
    }

    fn update(&mut self, event: Event) -> bool {
        match event {
            Event::PermissionRequestResult(PermissionStatus::Granted) => {
                self.permissions_granted = true;
                let plugin_id = get_plugin_ids().plugin_id;
                rename_plugin_pane(plugin_id, "Pull requests");
                self.fetch_stale();
                true
            }
            Event::PermissionRequestResult(PermissionStatus::Denied) => {
                self.notice = Some("The plugin needs its permissions to work.".to_owned());
                true
            }
            Event::RunCommandResult(exit_code, stdout, stderr, context) => {
                self.handle_command_result(exit_code, &stdout, &stderr, &context);
                true
            }
            Event::Timer(_) => {
                let changed = self.load_cache();
                self.fetch_stale();
                set_timeout(POLL_SECONDS);
                changed
            }
            Event::PaneUpdate(manifest) => {
                self.place(&manifest);
                false
            }
            Event::Visible(visible) => {
                if !visible {
                    return false;
                }
                // Show what another session fetched since the last poll.
                let changed = self.load_cache();
                self.fetch_stale();
                changed
            }
            Event::ModeUpdate(mode_info) => {
                let colors = Some(mode_info.style.colors);
                let changed = self.colors != colors;
                self.colors = colors;
                changed
            }
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            _ => false,
        }
    }

    fn render(&mut self, rows: usize, cols: usize) {
        let width = cols.saturating_sub(2);
        self.render_tabs(width);

        let mut help = "←/→ tab · ↑/↓ move · enter open".to_owned();
        for action in &self.actions {
            help.push_str(&format!(" · {} {}", action.key, action.label));
        }
        help.push_str(" · u update · M merge · r refresh · q close");
        print_text_with_coordinates(Text::from(&help).dim_all(), 1, rows.saturating_sub(1), Some(width), None);
        let tab = &self.tabs[self.tab.index()];
        if let (Some(error), Some(_)) = (&tab.error, &tab.prs) {
            // A failed refresh keeps the last results; say why they are not current.
            print_text_with_coordinates(
                Text::from(error).error_color_all(),
                1,
                rows.saturating_sub(2),
                Some(width),
                None,
            );
        } else if let Some(notice) = &self.notice {
            print_text_with_coordinates(Text::from(notice).color_all(1), 1, rows.saturating_sub(2), Some(width), None);
        }

        // Tabs, a blank line and the table header above; the notice and help line below.
        self.body_top = 3;
        self.body_height = rows.saturating_sub(self.body_top + 2);

        let message = match (&tab.prs, &tab.error, tab.loading) {
            (None, Some(error), _) => Some(Text::from(error).error_color_all()),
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
    /// LaunchOrFocusPlugin cannot size a floating pane, and Zellij shows a hidden plugin again at
    /// the default size, so the plugin places its pane each time it appears: where it was when it
    /// was last hidden, or centred at `size` the first time. Started from load_plugins, the pane
    /// is a hidden tiled pane until it is first opened.
    fn place(&mut self, manifest: &PaneManifest) {
        if !self.permissions_granted {
            return;
        }
        let id = get_plugin_ids().plugin_id;
        let Some(pane) = manifest.panes.values().flatten().find(|p| p.is_plugin && p.id == id) else {
            return;
        };
        let shown = pane.is_floating && !pane.is_suppressed;
        let was_shown = std::mem::replace(&mut self.shown, shown);
        if !shown {
            if was_shown {
                self.placement = self.geometry.take();
            }
            return;
        }
        if was_shown {
            // Moved or resized by the user (or by us just before): remember it for next time.
            self.geometry = Some((pane.pane_x, pane.pane_y, pane.pane_columns, pane.pane_rows));
            return;
        }
        let coordinates = match self.placement {
            Some((x, y, columns, rows)) => FloatingPaneCoordinates::new(
                Some(x.to_string()),
                Some(y.to_string()),
                Some(columns.to_string()),
                Some(rows.to_string()),
                None,
                None,
            ),
            None => centered(self.width, self.height),
        };
        if let Some(coordinates) = coordinates {
            change_floating_panes_coordinates(vec![(PaneId::Plugin(id), coordinates)]);
        }
    }

    // ---- fetching ----

    /// Take results from the shared cache that are newer than ours. True when something changed.
    fn load_cache(&mut self) -> bool {
        let mut changed = false;
        for tab in Tab::ALL {
            let Some((fetched_at, response)) = cache::read(tab) else { continue };
            if self.tabs[tab.index()].fetched_at.is_some_and(|ours| ours >= fetched_at) {
                continue;
            }
            self.apply(tab, &response, fetched_at);
            changed = true;
        }
        changed
    }

    /// Fetch the tabs whose results are older than `refresh_seconds`, unless another session is
    /// already fetching them.
    fn fetch_stale(&mut self) {
        if self.refresh_seconds == 0 {
            // Still fetch once when there is nothing at all to show.
            for tab in Tab::ALL {
                if self.tabs[tab.index()].fetched_at.is_none() {
                    self.fetch(tab, false);
                }
            }
            return;
        }
        let now = now();
        for tab in Tab::ALL {
            let fresh = self.tabs[tab.index()].fetched_at.is_some_and(|at| now - at < self.refresh_seconds);
            if !fresh {
                self.fetch(tab, false);
            }
        }
    }

    /// `force` (the `r` key) fetches even while another session holds the lock.
    fn fetch(&mut self, tab: Tab, force: bool) {
        if !self.permissions_granted {
            return;
        }
        let now = now();
        let state = &mut self.tabs[tab.index()];
        if state.loading || (!force && cache::locked(tab, now)) {
            return;
        }
        cache::lock(tab, now);
        state.loading = true;
        let query = format!("query={QUERY}");
        let search = format!("q={}", tab.search());
        let context = BTreeMap::from([(COMMAND.to_owned(), SEARCH.to_owned()), (TAB.to_owned(), format!("{tab:?}"))]);
        run_command(&["gh", "api", "graphql", "-f", &query, "-f", &search], context);
    }

    /// Show `response` (gh's raw answer) in `tab`. False when it can't be parsed.
    fn apply(&mut self, tab: Tab, response: &str, fetched_at: i64) -> bool {
        match parse(response, &self.ignore_authors) {
            Ok((me, prs)) => {
                self.me = me;
                let state = &mut self.tabs[tab.index()];
                // Keep the selection on the same PR when it is still listed.
                let selected_url = state.prs.as_ref().and_then(|p| p.get(state.selected)).map(|p| p.url.clone());
                state.selected = selected_url.and_then(|url| prs.iter().position(|p| p.url == url)).unwrap_or(0);
                state.prs = Some(prs);
                state.error = None;
                state.fetched_at = Some(fetched_at);
                true
            }
            Err(error) => {
                self.tabs[tab.index()].error = Some(error);
                false
            }
        }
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
                cache::unlock(tab);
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
                let fetched_at = now();
                if self.apply(tab, &stdout, fetched_at) {
                    cache::write(tab, fetched_at, &stdout);
                }
            }
            Some(OPEN) if exit_code != Some(0) => {
                self.notice = Some(format!("Could not open the PR: {}", last_line(&stderr)));
            }
            Some(CHANGE) if exit_code == Some(0) => {
                let field = |key: &str| context.get(key).map(String::as_str).unwrap_or_default();
                // "accepted": with a merge queue the PR is only queued, not merged yet.
                self.notice = Some(format!("{}: {} accepted", field(REFERENCE), field(LABEL)));
                for tab in Tab::ALL {
                    self.fetch(tab, true);
                }
            }
            Some(ACTION | CHANGE) if exit_code != Some(0) => {
                let label = context.get(LABEL).map(String::as_str).unwrap_or("command");
                let reason = match last_line(&stderr) {
                    "" => last_line(&stdout),
                    line => line,
                };
                self.notice = Some(format!("{label} failed: {reason}"));
            }
            _ => {}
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
            // Plain text, not ribbons: Zellij draws a ribbon's separators on the theme's
            // unselected background, a shade off the terminal's own.
            let label = format!(" {label} ");
            let label_width = label.chars().count();
            let text =
                if tab == self.tab { Text::from(&label).selected() } else { Text::from(&label).unbold_all().dim_all() };
            print_text_with_coordinates(text, x, 0, None, None);
            self.tab_spans.push((x, x + label_width));
            x += label_width + 1;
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
        let rows: Vec<Row> = visible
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
        let column_width = |header: &str, cell: &dyn Fn(&Row) -> usize| {
            rows.iter().map(cell).max().unwrap_or(0).max(header.chars().count())
        };
        let status = column_width("Review", &|r| r.2[0].0.chars().count())
            + column_width("CI", &|r| r.2[1].0.chars().count())
            + column_width("Merge", &|r| r.2[2].0.chars().count());
        // PR, author and last action, which shrink when the pane is narrow.
        let mut widths = [
            column_width("PR", &|r| r.0.chars().count()),
            if show_author { column_width("Author", &|r| r.1.as_deref().map_or(0, |a| a.chars().count())) } else { 0 },
            column_width("Last action", &|r| r.3.chars().count()),
        ];
        let columns = if show_author { 7 } else { 6 };
        // Zellij reserves a space after every column, the last one too, and drops a column that
        // doesn't fit whole; one more cell of slack keeps the last column clear of the edge.
        let budget = width.saturating_sub(status + columns + 1 + MIN_TITLE_WIDTH);
        let minimums = [MIN_REFERENCE_WIDTH, widths[1].min(MIN_AUTHOR_WIDTH), MIN_ACTION_WIDTH];
        fit_widths(&mut widths, &minimums, budget);
        let [reference_width, author_width, action_width] = widths;
        let rows: Vec<Row> = rows
            .into_iter()
            .map(|(reference, author, status, action)| {
                (
                    truncate_keeping(&reference, "#", reference_width),
                    author.map(|a| truncate(&a, author_width)),
                    status,
                    truncate_keeping(&action, " · ", action_width),
                )
            })
            .collect();
        let fixed = status + widths.iter().sum::<usize>();
        let title_width = width.saturating_sub(fixed + columns + 1).max(MIN_TITLE_WIDTH);

        let mut header = vec!["PR", "Title"];
        if show_author {
            header.push("Author");
        }
        header.extend(["Review", "CI", "Merge", "Last action"]);
        // Zellij draws table cells bold; only the PR and the status labels keep it.
        let mut table = Table::new().add_styled_row(header.into_iter().map(|h| Text::from(h).unbold_all()).collect());

        for (i, (pr, (reference, author, status, last_action))) in visible.iter().zip(rows).enumerate() {
            let selected = state.offset + i == state.selected;
            let style = |text: Text| if selected { text.selected() } else { text };
            let plain = |text: Text| style(text.unbold_all());
            let mut row = vec![
                style(Text::from(&reference).link_all(pr.url.clone())),
                plain(Text::from(truncate(&pr.title, title_width))),
            ];
            if let Some(author) = author {
                row.push(plain(Text::from(author)));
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
            row.push(plain(Text::from(last_action).dim_all()));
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

    /// Run the action bound to `key` for the selected PR, through `sh -c` from the home folder.
    fn run_action(&mut self, key: char) -> bool {
        let state = &self.tabs[self.tab.index()];
        let Some(pr) = state.prs.as_ref().and_then(|p| p.get(state.selected)) else {
            return false;
        };
        let Some(action) = self.actions.iter().find(|a| a.key == key) else {
            return false;
        };
        let command = fill(&action.command, pr);
        let context =
            BTreeMap::from([(COMMAND.to_owned(), ACTION.to_owned()), (LABEL.to_owned(), action.label.clone())]);
        self.notice = Some(format!("{}: {}", action.label, pr.reference()));
        run_command(&["sh", "-c", &command], context);
        true
    }

    /// Run `gh pr <arguments> <url>` for a PR, then fetch the lists again.
    fn change_pr(&mut self, pr: &Pr, label: String, arguments: &[&str]) {
        let reference = pr.reference();
        self.notice = Some(format!("{reference}: {label}…"));
        let context = BTreeMap::from([
            (COMMAND.to_owned(), CHANGE.to_owned()),
            (LABEL.to_owned(), label),
            (REFERENCE.to_owned(), reference),
        ]);
        run_command(&[&["gh", "pr"], arguments, &[&pr.url]].concat(), context);
    }

    fn selected_pr(&self) -> Option<Pr> {
        self.current_prs().get(self.tabs[self.tab.index()].selected).cloned()
    }

    /// Merge the base branch into the selected PR's branch.
    fn update_selected(&mut self) -> bool {
        let Some(pr) = self.selected_pr() else { return false };
        self.change_pr(&pr, "update".to_owned(), &["update-branch"]);
        true
    }

    /// Merge the selected PR with the first preferred method its repository allows.
    fn merge_selected(&mut self) -> bool {
        let Some(pr) = self.selected_pr() else { return false };
        match pr.merge_method(&self.merge_methods) {
            Some(method) => {
                let flag = format!("--{}", method.name());
                self.change_pr(&pr, format!("merge ({})", method.name()), &["merge", &flag]);
            }
            None => self.notice = Some(format!("{} allows none of the configured merge_methods", pr.repo)),
        }
        true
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
            }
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
            BareKey::Char('u') => self.update_selected(),
            BareKey::Char('M') => self.merge_selected(),
            BareKey::Char(c) if self.actions.iter().any(|a| a.key == c) => self.run_action(c),
            BareKey::Char('r') => {
                for tab in Tab::ALL {
                    self.fetch(tab, true);
                }
                true
            }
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
                    return hit.is_some_and(|i| self.switch_tab(Tab::ALL[i]));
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
            }
            _ => false,
        }
    }
}
