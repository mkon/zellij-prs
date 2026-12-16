//! Fetching and summarising pull requests: the GraphQL query `gh api graphql` runs, parsing its
//! output, and the short texts the table shows. Nothing here talks to Zellij, so it is tested
//! natively.

use serde::Deserialize;

/// One `gh api graphql` call per tab. The search (GitHub's advanced search, which understands `OR`
/// and parentheses) returns up to 50 open PRs, newest activity
/// first, with what the table needs: review decision, CI rollup of the head commit, merge state
/// and the last few timeline events (bots are skipped when picking the "last action").
pub const QUERY: &str = r#"
query($q: String!) {
  viewer { login }
  search(query: $q, type: ISSUE_ADVANCED, first: 50) {
    nodes {
      ... on PullRequest {
        number title url state isDraft mergeable mergeStateStatus reviewDecision headRefName
        repository { name owner { login } mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed }
        author { __typename login }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
        timelineItems(last: 10, itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW, PULL_REQUEST_COMMIT, HEAD_REF_FORCE_PUSHED_EVENT, REVIEW_REQUESTED_EVENT, READY_FOR_REVIEW_EVENT, CONVERT_TO_DRAFT_EVENT]) {
          nodes {
            __typename
            ... on IssueComment { author { __typename login } createdAt }
            ... on PullRequestReview { author { __typename login } state submittedAt }
            ... on PullRequestCommit { commit { committedDate author { name user { login } } } }
            ... on HeadRefForcePushedEvent { actor { __typename login } createdAt }
            ... on ReviewRequestedEvent { actor { __typename login } createdAt requestedReviewer { __typename ... on User { login } ... on Team { name } ... on Bot { login } } }
            ... on ReadyForReviewEvent { actor { __typename login } createdAt }
            ... on ConvertToDraftEvent { actor { __typename login } createdAt }
          }
        }
      }
    }
  }
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Authored,
    Assigned,
    ReviewRequested,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Authored, Tab::Assigned, Tab::ReviewRequested];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Authored => "Authored",
            Tab::Assigned => "Assigned",
            Tab::ReviewRequested => "Reviews",
        }
    }

    /// GitHub search query. The reviews tab has PRs whose review is requested from me, or that
    /// I reviewed (GitHub drops the request once I review, so a PR would vanish while its author
    /// answers). `user-review-requested` leaves out requests to my teams, like the review-requests
    /// skill.
    pub fn search(self) -> &'static str {
        match self {
            Tab::Authored => "is:pr is:open archived:false sort:updated-desc author:@me",
            Tab::Assigned => "is:pr is:open archived:false sort:updated-desc assignee:@me",
            Tab::ReviewRequested => {
                "is:pr is:open archived:false sort:updated-desc (user-review-requested:@me OR reviewed-by:@me) -author:@me"
            }
        }
    }

    pub fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_name(name: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| format!("{t:?}") == name)
    }
}

/// A way to merge a PR; `name` is both the setting's value and gh's flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    /// In the order they are preferred by default.
    pub const ALL: [MergeMethod; 3] = [MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase];

    pub fn name(self) -> &'static str {
        match self {
            MergeMethod::Squash => "squash",
            MergeMethod::Merge => "merge",
            MergeMethod::Rebase => "rebase",
        }
    }

    /// A comma-separated list of methods, most preferred first. The error is the unknown name.
    pub fn parse_list(list: &str) -> Result<Vec<MergeMethod>, String> {
        list.split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| MergeMethod::ALL.into_iter().find(|m| m.name() == name).ok_or_else(|| name.to_owned()))
            .collect()
    }
}

/// How a cell should be coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Bad,
    Waiting,
    Plain,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pr {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub branch: String,
    pub draft: bool,
    pub review: Option<String>,
    pub checks: Option<String>,
    pub mergeable: Option<String>,
    pub merge_state: Option<String>,
    pub last_action: Option<Action>,
    /// Merge methods the repository allows.
    pub merge_methods: Vec<MergeMethod>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub who: String,
    pub what: String,
    pub at: String,
}

impl Pr {
    pub fn reference(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    /// The first of `preferred` that the repository allows.
    pub fn merge_method(&self, preferred: &[MergeMethod]) -> Option<MergeMethod> {
        preferred.iter().copied().find(|m| self.merge_methods.contains(m))
    }

    pub fn review_cell(&self) -> (String, Tone) {
        match self.review.as_deref() {
            Some("APPROVED") => ("✓ approved".into(), Tone::Good),
            Some("CHANGES_REQUESTED") => ("✗ changes".into(), Tone::Bad),
            Some("REVIEW_REQUIRED") => ("● needed".into(), Tone::Waiting),
            _ => ("–".into(), Tone::Plain),
        }
    }

    pub fn ci_cell(&self) -> (String, Tone) {
        match self.checks.as_deref() {
            Some("SUCCESS") => ("✓ passing".into(), Tone::Good),
            Some("FAILURE") | Some("ERROR") => ("✗ failing".into(), Tone::Bad),
            Some("PENDING") | Some("EXPECTED") => ("● running".into(), Tone::Waiting),
            _ => ("– none".into(), Tone::Plain),
        }
    }

    /// Draft first, then what blocks merging. `mergeStateStatus` says BLOCKED for a missing
    /// review or failing checks, which the other columns already show, so it reads "blocked" only.
    pub fn merge_cell(&self) -> (String, Tone) {
        if self.draft {
            return ("draft".into(), Tone::Plain);
        }
        if self.mergeable.as_deref() == Some("CONFLICTING") {
            return ("✗ conflicts".into(), Tone::Bad);
        }
        match self.merge_state.as_deref() {
            Some("CLEAN") | Some("HAS_HOOKS") => ("✓ ready".into(), Tone::Good),
            Some("BEHIND") => ("● behind".into(), Tone::Waiting),
            Some("BLOCKED") => ("blocked".into(), Tone::Plain),
            Some("UNSTABLE") => ("● unstable".into(), Tone::Waiting),
            Some("DIRTY") => ("✗ conflicts".into(), Tone::Bad),
            _ => ("?".into(), Tone::Plain),
        }
    }

    /// e.g. "alice approved · 2h", with "you" for the viewer.
    pub fn last_action_cell(&self, me: &str, now: i64) -> String {
        match &self.last_action {
            Some(action) => {
                let who = if action.who == me { "you" } else { action.who.as_str() };
                let ago = parse_timestamp(&action.at).map(|t| age(now - t)).unwrap_or_default();
                format!("{who} {} · {ago}", action.what)
            }
            None => "–".into(),
        }
    }
}

// ---- parsing ----

#[derive(Deserialize)]
struct Response {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    viewer: Login,
    search: Search,
}

#[derive(Deserialize)]
struct Search {
    nodes: Vec<Option<Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    number: Option<u64>,
    title: Option<String>,
    url: Option<String>,
    state: Option<String>,
    is_draft: Option<bool>,
    mergeable: Option<String>,
    merge_state_status: Option<String>,
    review_decision: Option<String>,
    head_ref_name: Option<String>,
    repository: Option<Repository>,
    author: Option<Actor>,
    commits: Option<Commits>,
    timeline_items: Option<Timeline>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name: String,
    owner: Option<Login>,
    #[serde(default)]
    merge_commit_allowed: bool,
    #[serde(default)]
    squash_merge_allowed: bool,
    #[serde(default)]
    rebase_merge_allowed: bool,
}

impl Repository {
    fn merge_methods(&self) -> Vec<MergeMethod> {
        let allowed = |method: &MergeMethod| match method {
            MergeMethod::Squash => self.squash_merge_allowed,
            MergeMethod::Merge => self.merge_commit_allowed,
            MergeMethod::Rebase => self.rebase_merge_allowed,
        };
        MergeMethod::ALL.into_iter().filter(allowed).collect()
    }
}

#[derive(Deserialize)]
struct Actor {
    #[serde(rename = "__typename")]
    typename: Option<String>,
    login: String,
}

impl Actor {
    fn is_bot(&self) -> bool {
        self.typename.as_deref() == Some("Bot") || is_bot_login(&self.login)
    }
}

/// GitHub reports some bots (Copilot's reviewer, apps) as users or under an `app/` prefix.
fn is_bot_login(login: &str) -> bool {
    let login = login.to_ascii_lowercase();
    login.ends_with("[bot]") || login.starts_with("app/") || login.starts_with("copilot") || login == "github-actions"
}

#[derive(Deserialize)]
struct Commits {
    nodes: Vec<CommitNode>,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: HeadCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadCommit {
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    state: String,
}

#[derive(Deserialize)]
struct Timeline {
    nodes: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
#[allow(clippy::enum_variant_names, reason = "variants are GitHub's GraphQL type names")]
enum Event {
    IssueComment {
        author: Option<Actor>,
        #[serde(rename = "createdAt")]
        created_at: String,
    },
    PullRequestReview {
        author: Option<Actor>,
        state: String,
        #[serde(rename = "submittedAt")]
        submitted_at: Option<String>,
    },
    PullRequestCommit {
        commit: PushedCommit,
    },
    HeadRefForcePushedEvent {
        actor: Option<Actor>,
        #[serde(rename = "createdAt")]
        created_at: String,
    },
    ReviewRequestedEvent {
        actor: Option<Actor>,
        #[serde(rename = "createdAt")]
        created_at: String,
        #[serde(rename = "requestedReviewer")]
        requested_reviewer: Option<Reviewer>,
    },
    ReadyForReviewEvent {
        actor: Option<Actor>,
        #[serde(rename = "createdAt")]
        created_at: String,
    },
    ConvertToDraftEvent {
        actor: Option<Actor>,
        #[serde(rename = "createdAt")]
        created_at: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushedCommit {
    committed_date: String,
    author: Option<GitAuthor>,
}

#[derive(Deserialize)]
struct GitAuthor {
    name: Option<String>,
    user: Option<Login>,
}

#[derive(Deserialize)]
struct Reviewer {
    #[serde(rename = "__typename")]
    typename: Option<String>,
    login: Option<String>,
    name: Option<String>,
}

impl Event {
    /// The event as an action, or `None` for bots, `ignored` logins and events we don't show.
    fn action(self, ignored: &[String]) -> Option<Action> {
        let is_ignored = |login: &str| is_bot_login(login) || ignored.iter().any(|i| i.eq_ignore_ascii_case(login));
        let human = |actor: Option<Actor>| actor.filter(|a| !a.is_bot() && !is_ignored(&a.login)).map(|a| a.login);
        let (who, what, at) = match self {
            Event::IssueComment { author, created_at } => (human(author)?, "commented".to_owned(), created_at),
            Event::PullRequestReview { author, state, submitted_at } => {
                let what = match state.as_str() {
                    "APPROVED" => "approved",
                    "CHANGES_REQUESTED" => "requested changes",
                    "COMMENTED" => "reviewed",
                    "DISMISSED" => "review dismissed",
                    _ => return None, // PENDING: a review not submitted yet
                };
                (human(author)?, what.to_owned(), submitted_at?)
            }
            Event::PullRequestCommit { commit } => {
                let author = commit.author?;
                let who = author.user.map(|u| u.login).or(author.name)?;
                if is_ignored(&who) {
                    return None;
                }
                (who, "pushed".to_owned(), commit.committed_date)
            }
            Event::HeadRefForcePushedEvent { actor, created_at } => {
                (human(actor)?, "force-pushed".to_owned(), created_at)
            }
            Event::ReviewRequestedEvent { actor, created_at, requested_reviewer } => {
                // Requests to bots (Copilot) are not someone waiting on a person.
                let reviewer = requested_reviewer?;
                let whom = reviewer.login.or(reviewer.name)?;
                if reviewer.typename.as_deref() == Some("Bot") || is_ignored(&whom) {
                    return None;
                }
                (human(actor)?, format!("requested {whom}"), created_at)
            }
            Event::ReadyForReviewEvent { actor, created_at } => (human(actor)?, "marked ready".to_owned(), created_at),
            Event::ConvertToDraftEvent { actor, created_at } => {
                (human(actor)?, "made it a draft".to_owned(), created_at)
            }
            Event::Other => return None,
        };
        Some(Action { who, what, at })
    }
}

/// The viewer's login and the PRs of one search. PRs by bots or by `ignore_authors` are left out.
pub fn parse(json: &str, ignore_authors: &[String]) -> Result<(String, Vec<Pr>), String> {
    let response: Response = serde_json::from_str(json).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    let me = response.data.viewer.login;
    let prs = response
        .data
        .search
        .nodes
        .into_iter()
        .flatten()
        .filter_map(|node| {
            // The search index lags behind, so a PR merged just now can still be found as open.
            if node.state.as_deref().is_some_and(|state| state != "OPEN") {
                return None;
            }
            let author = node.author?;
            if author.is_bot() || ignore_authors.iter().any(|a| a.eq_ignore_ascii_case(&author.login)) {
                return None;
            }
            // Commits and timeline come oldest first; the latest human event wins. Comparing the
            // timestamps keeps a late-listed old commit (committedDate is the author date) from
            // hiding a newer comment.
            let last_action = node
                .timeline_items
                .map(|t| t.nodes)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|event| event.action(ignore_authors))
                .max_by(|a, b| a.at.cmp(&b.at));
            let repository = node.repository?;
            let merge_methods = repository.merge_methods();
            Some(Pr {
                owner: repository.owner.map(|o| o.login).unwrap_or_default(),
                repo: repository.name,
                number: node.number?,
                title: node.title.unwrap_or_default(),
                url: node.url?,
                author: author.login,
                branch: node.head_ref_name.unwrap_or_default(),
                draft: node.is_draft.unwrap_or(false),
                review: node.review_decision,
                checks: node
                    .commits
                    .and_then(|c| c.nodes.into_iter().last())
                    .and_then(|c| c.commit.status_check_rollup)
                    .map(|r| r.state),
                mergeable: node.mergeable,
                merge_state: node.merge_state_status,
                last_action,
                merge_methods,
            })
        })
        .collect();
    Ok((me, prs))
}

// ---- actions ----

/// `template` with `{owner}`, `{repo}`, `{number}`, `{url}`, `{branch}`, `{author}` and `{title}`
/// replaced by the PR's values, each quoted for `sh`, so a title can't break the command.
pub fn fill(template: &str, pr: &Pr) -> String {
    let number = pr.number.to_string();
    let value = |name: &str| match name {
        "owner" => Some(shell_quote(&pr.owner)),
        "repo" => Some(shell_quote(&pr.repo)),
        "number" => Some(number.clone()),
        "url" => Some(shell_quote(&pr.url)),
        "branch" => Some(shell_quote(&pr.branch)),
        "author" => Some(shell_quote(&pr.author)),
        "title" => Some(shell_quote(&pr.title)),
        _ => None,
    };
    // One pass over the template, so a value that contains "{title}" is not replaced again.
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}').and_then(|close| Some((close, value(&after[..close])?))) {
            Some((close, value)) => {
                out.push_str(&value);
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `value` as one `sh` word. Plain values stay as they are, so `{owner}/{repo}` reads `o/r`.
fn shell_quote(value: &str) -> String {
    let plain = !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:#@+=,%".contains(c));
    if plain { value.to_owned() } else { format!("'{}'", value.replace('\'', "'\\''")) }
}

// ---- time ----

/// Seconds since the epoch of a GitHub timestamp like `2026-11-30T08:05:39Z`.
pub fn parse_timestamp(value: &str) -> Option<i64> {
    let (date, time) = value.trim_end_matches('Z').split_once('T')?;
    let mut date = date.splitn(3, '-').map(|p| p.parse::<i64>());
    let (y, m, d) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let mut time = time.splitn(3, ':').map(|p| p.split('.').next().unwrap_or("").parse::<i64>());
    let (hh, mm, ss) = (time.next()?.ok()?, time.next()?.ok()?, time.next()?.ok()?);
    Some(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "now", "5m", "3h", "2d", "6w".
pub fn age(seconds: i64) -> String {
    let s = seconds.max(0);
    match s {
        0..=59 => "now".into(),
        60..=3_599 => format!("{}m", s / 60),
        3_600..=86_399 => format!("{}h", s / 3_600),
        86_400..=1_209_599 => format!("{}d", s / 86_400),
        _ => format!("{}w", s / 604_800),
    }
}

/// Cut `text` to `width` characters, ending with "…" when shortened.
pub fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

/// Cut `text` to `width` characters, shortening only the part before the last `keep` (such as
/// "#123" or " · 2h"), so that part stays readable.
pub fn truncate_keeping(text: &str, keep: &str, width: usize) -> String {
    match text.rfind(keep) {
        Some(at) if text.chars().count() > width => {
            let suffix = &text[at..];
            let room = width.saturating_sub(suffix.chars().count());
            if room == 0 {
                return truncate(text, width);
            }
            format!("{}{suffix}", truncate(&text[..at], room))
        }
        _ => truncate(text, width),
    }
}

/// Shrink `widths` until they add up to at most `budget`, one character at a time from the
/// widest column, none below its entry in `minimums`.
pub fn fit_widths(widths: &mut [usize], minimums: &[usize], budget: usize) {
    while widths.iter().sum::<usize>() > budget {
        let widest = widths
            .iter()
            .zip(minimums)
            .enumerate()
            .filter(|(_, (width, minimum))| width > minimum)
            .max_by_key(|(_, (width, _))| **width)
            .map(|(i, _)| i);
        match widest {
            Some(i) => widths[i] -= 1,
            None => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"data":{"viewer":{"login":"mkon"},"search":{"nodes":[
      {"number":6399,"title":"PROJ-1: Thing","url":"https://github.com/o/backend/pull/6399",
       "isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":"REVIEW_REQUIRED",
       "repository":{"name":"backend"},"author":{"__typename":"User","login":"alice"},
       "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"FAILURE"}}}]},
       "timelineItems":{"nodes":[
         {"__typename":"PullRequestCommit","commit":{"committedDate":"2026-11-29T10:00:00Z","author":{"name":"Alice","user":{"login":"alice"}}}},
         {"__typename":"IssueComment","author":{"__typename":"User","login":"mkon"},"createdAt":"2026-11-30T07:00:00Z"},
         {"__typename":"PullRequestReview","author":{"__typename":"Bot","login":"copilot-pull-request-reviewer"},"state":"COMMENTED","submittedAt":"2026-11-30T08:00:00Z"},
         {"__typename":"LabeledEvent"},
         {"__typename":"IssueComment","author":{"__typename":"User","login":"my-ci-bot"},"createdAt":"2026-11-30T08:10:00Z"},
         {"__typename":"ReviewRequestedEvent","actor":{"__typename":"User","login":"alice"},"createdAt":"2026-11-30T08:20:00Z","requestedReviewer":{"__typename":"Bot","login":"copilot-pull-request-reviewer"}}
       ]}},
      {"number":7,"title":"Bump x","url":"u","repository":{"name":"r"},"author":{"__typename":"Bot","login":"dependabot"},
       "timelineItems":{"nodes":[]}},
      {"number":8,"title":"Snyk","url":"u","repository":{"name":"r"},"author":{"__typename":"User","login":"my-ci-bot"},
       "timelineItems":{"nodes":[]}},
      {}
    ]}}}"#;

    #[test]
    fn parses_prs_and_skips_bots() {
        let (me, prs) = parse(SAMPLE, &["my-ci-bot".to_owned()]).unwrap();
        assert_eq!(me, "mkon");
        assert_eq!(prs.len(), 1);
        let pr = &prs[0];
        assert_eq!(pr.reference(), "backend#6399");
        assert_eq!(pr.checks.as_deref(), Some("FAILURE"));
        assert_eq!(
            pr.last_action,
            Some(Action { who: "mkon".into(), what: "commented".into(), at: "2026-11-30T07:00:00Z".into() })
        );
    }

    #[test]
    fn describes_the_last_action_relative_to_now() {
        let now = parse_timestamp("2026-11-30T09:30:00Z").unwrap();
        // The bot review request is skipped either way; my-ci-bot's comment only when ignored.
        let (me, prs) = parse(SAMPLE, &[]).unwrap();
        assert_eq!(prs[0].last_action_cell(&me, now), "my-ci-bot commented · 1h");
        let (me, prs) = parse(SAMPLE, &["my-ci-bot".to_owned()]).unwrap();
        assert_eq!(prs[0].last_action_cell(&me, now), "you commented · 2h");
    }

    #[test]
    fn reports_graphql_errors_readably() {
        assert!(parse(r#"{"errors":[{"message":"bad"}]}"#, &[]).is_err());
    }

    #[test]
    fn parses_timestamps() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp("2026-11-30T08:05:39Z"), Some(1_796_025_939));
        assert_eq!(parse_timestamp("nonsense"), None);
    }

    #[test]
    fn formats_ages() {
        assert_eq!(age(10), "now");
        assert_eq!(age(300), "5m");
        assert_eq!(age(7_200), "2h");
        assert_eq!(age(3 * 86_400), "3d");
        assert_eq!(age(30 * 86_400), "4w");
    }

    #[test]
    fn fills_action_templates_with_quoted_values() {
        let mut pr = parse(SAMPLE, &[]).unwrap().1.remove(0);
        pr.owner = "acme".into();
        pr.branch = "mkon/thing".into();
        assert_eq!(fill("review-pr {owner}/{repo} {number}", &pr), "review-pr acme/backend 6399");
        pr.title = "It's a \"title\"; rm -rf /".into();
        assert_eq!(fill("echo {title}", &pr), "echo 'It'\\''s a \"title\"; rm -rf /'");
        pr.branch = "{title}".into();
        assert_eq!(fill("git switch {branch} # {unknown}", &pr), "git switch '{title}' # {unknown}");
    }

    #[test]
    fn leaves_out_merged_prs_the_search_still_finds() {
        let merged = SAMPLE.replace(r#""isDraft":false"#, r#""isDraft":false,"state":"MERGED""#);
        let numbers = |json: &str| parse(json, &[]).unwrap().1.iter().map(|p| p.number).collect::<Vec<_>>();
        assert_eq!(numbers(SAMPLE), [6399, 8]);
        assert_eq!(numbers(&merged), [8]);
    }

    #[test]
    fn picks_the_first_merge_method_the_repository_allows() {
        let json = SAMPLE.replace(
            r#"{"name":"backend"}"#,
            r#"{"name":"backend","mergeCommitAllowed":true,"squashMergeAllowed":false,"rebaseMergeAllowed":true}"#,
        );
        let pr = parse(&json, &[]).unwrap().1.remove(0);
        assert_eq!(pr.merge_method(&MergeMethod::ALL), Some(MergeMethod::Merge));
        assert_eq!(pr.merge_method(&[MergeMethod::Rebase, MergeMethod::Merge]), Some(MergeMethod::Rebase));
        assert_eq!(pr.merge_method(&[MergeMethod::Squash]), None);
    }

    #[test]
    fn parses_merge_method_lists() {
        assert_eq!(MergeMethod::parse_list("rebase, squash"), Ok(vec![MergeMethod::Rebase, MergeMethod::Squash]));
        assert_eq!(MergeMethod::parse_list("squash,mergem"), Err("mergem".to_owned()));
    }

    #[test]
    fn truncates_with_an_ellipsis() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
    }

    #[test]
    fn truncates_keeping_the_suffix() {
        assert_eq!(truncate_keeping("kaia-core-correction-frontend#242", "#", 12), "kaia-co…#242");
        assert_eq!(truncate_keeping("alice requested backend-team · 2h", " · ", 16), "alice requ… · 2h");
        assert_eq!(truncate_keeping("backend#1", "#", 20), "backend#1");
        assert_eq!(truncate_keeping("abcdef", "#", 4), "abc…");
    }

    #[test]
    fn shrinks_the_widest_columns_first() {
        let mut widths = [33, 10, 30];
        fit_widths(&mut widths, &[12, 8, 16], 60);
        assert_eq!(widths, [25, 10, 25]);
        fit_widths(&mut widths, &[12, 8, 16], 10);
        assert_eq!(widths, [12, 8, 16]);
    }

    #[test]
    fn colours_merge_state() {
        let mut pr = parse(SAMPLE, &[]).unwrap().1.remove(0);
        assert_eq!(pr.merge_cell(), ("blocked".into(), Tone::Plain));
        pr.mergeable = Some("CONFLICTING".into());
        assert_eq!(pr.merge_cell().1, Tone::Bad);
        pr.draft = true;
        assert_eq!(pr.merge_cell().0, "draft");
    }
}
