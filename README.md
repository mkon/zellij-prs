# zellij-prs

A Zellij plugin with an overview of my open GitHub pull requests, in three tabs:

| tab              | search                          |
|------------------|---------------------------------|
| Authored         | `author:@me`                    |
| Assigned         | `assignee:@me`                  |
| Review requested | `user-review-requested:@me`     |

Each row shows the PR (`repo#number`, a link), title, author (not in Authored), review decision,
CI rollup of the head commit, merge state (draft, conflicts, behind, ready, blocked) and the last
human action (comment, review, push, force-push, review request, draft/ready) with its age. Bot
PRs and bot events (Copilot reviews, `[bot]` accounts) are left out.

Data comes from one `gh api graphql` search per tab (see `QUERY` in `src/prs.rs`), so `gh` must
be installed and logged in, and on the `PATH` of the Zellij server. A search takes a few seconds,
so results are shared through the plugin's `/cache` folder, which Zellij keeps per plugin location
for all sessions (on macOS `~/Library/Caches/org.Zellij-Contributors.Zellij/file:<path to the
wasm>/plugin_cache`; see `src/cache.rs`):

- On load and when shown, the plugin shows the cached results, before it fetches anything.
- Every 30 seconds it takes newer results another session wrote, and fetches a tab only when the
  cache is older than `refresh` and no other session is fetching it (a lock file, 60 seconds).
- `r` fetches all tabs at once; a failed fetch keeps the last results and shows the error.

Start it with `load_plugins` so a session has an instance before it is opened. `LaunchOrFocusPlugin`
can't size a floating pane (zellij-org/zellij#6032) and Zellij shows a hidden plugin again at the
default size, so the plugin places its own pane whenever it appears: centred at `size` the first
time, then where it was when it was last hidden. Pinning is not restored.

## Build

```sh
cargo build --release
```

The plugin is `target/wasm32-wasip1/release/zellij-prs.wasm`. Unit tests run natively:

```sh
cargo test --target aarch64-apple-darwin
```

## Configuration

| key              | meaning                                                                      |
|------------------|------------------------------------------------------------------------------|
| `ignore_authors` | Comma-separated logins whose PRs are left out, e.g. a CI user (default none) |
| `refresh`        | Age in seconds at which cached results are fetched again; `0` fetches only on `r` (default `300`) |
| `tab`            | Tab shown first: `Authored`, `Assigned` or `ReviewRequested` (default `Authored`) |
| `open_command`   | Command that opens a PR URL (default `open`)                                 |
| `size`           | Width and height of the floating pane in percent, centred (default `80`; `default` keeps Zellij's size) |

```kdl
load_plugins {
    "file:~/.cargo/bin/zellij-prs.wasm" {
        ignore_authors "my-ci-bot"
    }
}

keybinds {
    shared_except "locked" {
        bind "Ctrl Super p" {
            LaunchOrFocusPlugin "file:~/.cargo/bin/zellij-prs.wasm" {
                floating true
                move_to_focused_tab true
                ignore_authors "my-ci-bot"
            }
        }
    }
}
```

The plugin settings must be the same in both places: `LaunchOrFocusPlugin` only reuses the
background instance when location and settings match.

## Keys

| key                         | action                         |
|-----------------------------|--------------------------------|
| `←`/`→`, `h`/`l`, `Tab`/`Shift Tab`, `1`–`3` | switch tab    |
| `↑`/`↓`, `j`/`k`, `PageUp`/`PageDown`, `g`/`G` | move        |
| `Enter`, `o`, click on the selected row | open the PR in the browser |
| `r`                         | refresh now                    |
| `q`, `Esc`                  | hide (keeps the data)          |
