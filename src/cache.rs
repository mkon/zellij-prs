//! Search results shared by every instance of the plugin. Zellij maps `/cache` to one folder per
//! plugin location for all sessions, so one session's fetch serves the others, and a new session
//! renders the lists before it fetches anything.
//!
//! Each tab has `<Tab>.json`: the fetch time in seconds on the first line, then `gh`'s raw
//! answer, so every instance applies its own `ignore_authors`. `<Tab>.lock` holds the start time
//! of a fetch in progress, so sessions don't all fetch the same tab at once.

use std::fs;

use crate::prs::Tab;

const DIR: &str = "/cache";

/// A lock older than this belongs to a fetch that died; `gh` normally takes a few seconds.
pub const LOCK_SECONDS: i64 = 60;

fn path(tab: Tab, extension: &str) -> String {
    format!("{DIR}/{tab:?}.{extension}")
}

pub fn encode(fetched_at: i64, response: &str) -> String {
    format!("{fetched_at}\n{response}")
}

pub fn decode(contents: &str) -> Option<(i64, &str)> {
    let (fetched_at, response) = contents.split_once('\n')?;
    Some((fetched_at.trim().parse().ok()?, response))
}

/// The cached answer for `tab` and when it was fetched.
pub fn read(tab: Tab) -> Option<(i64, String)> {
    let contents = fs::read_to_string(path(tab, "json")).ok()?;
    let (fetched_at, response) = decode(&contents)?;
    Some((fetched_at, response.to_owned()))
}

/// Written to a temporary file and renamed, so other sessions never read half a file.
pub fn write(tab: Tab, fetched_at: i64, response: &str) {
    let temporary = path(tab, "json.tmp");
    if fs::write(&temporary, encode(fetched_at, response)).is_ok() {
        let _ = fs::rename(&temporary, path(tab, "json"));
    }
}

/// Whether another session started fetching `tab` less than `LOCK_SECONDS` ago.
pub fn locked(tab: Tab, now: i64) -> bool {
    fs::read_to_string(path(tab, "lock"))
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .is_some_and(|started| now - started < LOCK_SECONDS)
}

pub fn lock(tab: Tab, now: i64) {
    let _ = fs::write(path(tab, "lock"), now.to_string());
}

pub fn unlock(tab: Tab) {
    let _ = fs::remove_file(path(tab, "lock"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_the_fetch_time_and_answer() {
        let encoded = encode(1_796_025_939, "{\"data\":\n{}}");
        assert_eq!(decode(&encoded), Some((1_796_025_939, "{\"data\":\n{}}")));
    }

    #[test]
    fn rejects_files_without_a_fetch_time() {
        assert_eq!(decode("{\"data\":{}}"), None);
        assert_eq!(decode("soon\n{}"), None);
    }
}
