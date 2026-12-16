# zellij-prs

A Zellij plugin showing your open GitHub pull requests, in three tabs:

| tab      | search                                                           |
|----------|------------------------------------------------------------------|
| Authored | `author:@me`                                                     |
| Assigned | `assignee:@me`                                                   |
| Reviews  | `(user-review-requested:@me OR reviewed-by:@me) -author:@me`     |

Reviews has the PRs you reviewed too, not only those waiting for your review: GitHub drops your
review request once you review, and the PR should stay in sight while its author answers.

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
- File names include a hash of the GraphQL query, so sessions still running an older build
  (with a different query) never feed this one answers that lack fields.
- Every 30 seconds it takes newer results another session wrote, and fetches a tab only when the
  cache is older than `refresh` and no other session is fetching it (a lock file, 60 seconds).
- `r` fetches all tabs at once; a failed fetch keeps the last results and shows the error.

Start it with `load_plugins` so a session has an instance before it is opened. `LaunchOrFocusPlugin`
can't size a floating pane (zellij-org/zellij#6032) and Zellij shows a hidden plugin again at the
default size, so the plugin places its own pane whenever it appears: centred at `width` and
`height` the first time, then where it was when it was last hidden. Pinning is not restored.

## Install

```sh
rustup target add wasm32-wasip1
cargo install --git https://github.com/mkon/zellij-prs --target wasm32-wasip1
```

This builds the latest `main` and installs the plugin as `~/.cargo/bin/zellij-prs.wasm`, the
location the configuration below uses. Run the install again with `--force` to update.

## Build

In a clone, the target and toolchain come from the repository's config:

```sh
cargo build --release
```

The plugin is `target/wasm32-wasip1/release/zellij-prs.wasm`. Unit tests run natively:

```sh
cargo test --target "$(rustc --print host-tuple)"
```

## Configuration

| key              | meaning                                                                      |
|------------------|------------------------------------------------------------------------------|
| `ignore_authors` | Comma-separated logins whose PRs are left out, e.g. a CI user (default none) |
| `refresh`        | Age in seconds at which cached results are fetched again; `0` fetches only on `r` (default `300`) |
| `tab`            | Tab shown first: `Authored`, `Assigned` or `ReviewRequested` (default `Authored`) |
| `open_command`   | Command that opens a PR URL (default `open`)                                 |
| `size`           | Width and height of the floating pane in percent, centred (default `80`; `default` keeps Zellij's size) |
| `width`, `height` | Width or height alone, in percent or `default` (default: `size`)            |
| `merge_methods`  | Comma-separated merge methods for `M`, most preferred first; the first one the repository allows is used (default `squash,merge,rebase`) |
| `command_<key>`  | Shell command run for the selected PR on `<key>` (see Actions)               |
| `label_<key>`    | Name of that command in the help line (default: the command)                 |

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

## Actions

`command_<key>` binds a one-character key to a shell command for the selected PR, run with
`sh -c` from the home folder. These placeholders are filled in, each quoted for the shell (so
don't quote them again): `{owner}`, `{repo}`, `{number}`, `{url}`, `{branch}`, `{author}`,
`{title}`. The plugin's own keys (`q r o u M h j k l g G 1 2 3`) can't be bound. When the command
fails, its last line of output is shown.

```kdl
command_a "gh pr review {number} --repo {owner}/{repo} --approve"
label_a "approve"
```

## Keys

| key                         | action                         |
|-----------------------------|--------------------------------|
| `←`/`→`, `h`/`l`, `Tab`/`Shift Tab`, `1`–`3` | switch tab    |
| `↑`/`↓`, `j`/`k`, `PageUp`/`PageDown`, `g`/`G` | move        |
| `Enter`, `o`, click on the selected row | open the PR in the browser |
| `u`                         | update the PR's branch with its base branch (a merge commit) |
| `M`                         | merge the PR, without asking again (see below) |
| `r`                         | refresh now                    |
| `q`, `Esc`                  | hide (keeps the data)          |
| a `command_<key>` key       | run that action for the PR     |

`M` runs `gh pr merge` with the first of `merge_methods` that the repository's settings allow. In a
repository with a merge queue, GitHub queues the PR (or turns on auto-merge while checks are still
running) and the queue decides the method. GitHub's reason is shown when it refuses the merge, and
the lists are fetched again after a successful `u` or `M`.
