//! The GitHub pull request a Session's agent is working on, detected from
//! its provider transcript.
//!
//! The Host scans each agent Session's conversation for GitHub pull request
//! links (`https://github.com/<owner>/<repo>/pull/<n>`, as printed by
//! `gh pr create`/`gh pr view` or pasted by the user) and keeps the last one
//! that belongs to the Session's own repository (its working directory's
//! `origin` remote, when that is a GitHub remote). The result is the
//! `pull-request.json` marker beside the Session, which both Host kinds
//! publish as the additive `pullRequest` summary field so Controllers can
//! show a link. It is a link only: Unpeel never grows a diff or PR-review
//! surface.
//!
//! Scanning is incremental (only bytes appended since the last pass) and
//! runs off the worker's tick thread; nothing here touches the network.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PULL_REQUEST_MARKER: &str = "pull-request.json";

/// How much of a transcript's tail the first pass reads. Older mentions are
/// unlikely to be the current PR, and the cap bounds a worker start with
/// many long conversations.
const FIRST_SCAN_TAIL_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PullRequestRef {
    pub url: String,
    /// `owner/name`, as written in the link.
    pub repo: String,
    pub number: u64,
}

impl PullRequestRef {
    pub fn controller_json(&self) -> serde_json::Value {
        serde_json::json!({
            "url": self.url,
            "repo": self.repo,
            "number": self.number,
        })
    }
}

pub fn read_pull_request_marker_in(dir: &Path) -> Option<PullRequestRef> {
    let raw = std::fs::read(dir.join(PULL_REQUEST_MARKER)).ok()?;
    serde_json::from_slice::<PullRequestRef>(&raw)
        .ok()
        .filter(|marker| marker.number > 0 && marker.url.starts_with("https://github.com/"))
}

pub fn pull_request_marker(session_id: &str) -> Option<PullRequestRef> {
    read_pull_request_marker_in(&crate::session_host::session_dir(session_id))
}

fn write_pull_request_marker_in(dir: &Path, marker: &PullRequestRef) -> std::io::Result<()> {
    let body = serde_json::to_vec(marker).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!(".{PULL_REQUEST_MARKER}.tmp"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, dir.join(PULL_REQUEST_MARKER))
}

/// Every GitHub pull request link in `text`, in order of appearance.
pub fn pull_request_links(text: &str) -> Vec<PullRequestRef> {
    const PREFIX: &str = "github.com/";
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let after = &rest[at + PREFIX.len()..];
        rest = after;
        let mut parts = after.splitn(4, '/');
        let (Some(owner), Some(repo), Some("pull"), Some(tail)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !valid_name(owner) || !valid_name(repo) {
            continue;
        }
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() || digits.len() > 9 {
            continue;
        }
        // `/pull/12abc` is not a PR link; `/pull/12/files`, `/pull/12)`,
        // `/pull/12"` and `/pull/12#…` are.
        if tail[digits.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let Ok(number) = digits.parse::<u64>() else {
            continue;
        };
        if number == 0 {
            continue;
        }
        found.push(PullRequestRef {
            url: format!("https://github.com/{owner}/{repo}/pull/{number}"),
            repo: format!("{owner}/{repo}"),
            number,
        });
    }
    found
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The last link that belongs to `repo` (case-insensitive `owner/name`), or
/// the last link of all when the Session's repository is unknown.
pub fn pick_pull_request(links: &[PullRequestRef], repo: Option<&str>) -> Option<PullRequestRef> {
    links
        .iter()
        .rev()
        .find(|link| repo.is_none_or(|repo| link.repo.eq_ignore_ascii_case(repo)))
        .cloned()
}

/// `owner/name` of a GitHub remote URL (`https://github.com/o/r(.git)`,
/// `git@github.com:o/r(.git)`, `ssh://git@github.com/o/r`).
pub fn github_repo_from_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let path = url
        .split_once("github.com/")
        .or_else(|| url.split_once("github.com:"))?
        .1;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    (valid_name(owner) && valid_name(repo)).then(|| format!("{owner}/{repo}"))
}

/// What a Session's working directory says about its repository.
#[derive(Debug, Clone)]
enum RepoIdentity {
    /// A GitHub remote: only its PRs count.
    GitHub(String),
    /// Not a git checkout, or a non-GitHub remote: any PR link counts.
    Unknown,
}

fn repo_identity(cwd: &str) -> RepoIdentity {
    if cwd.is_empty() || !Path::new(cwd).is_dir() {
        return RepoIdentity::Unknown;
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["config", "--get", "remote.origin.url"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => {
            match github_repo_from_remote(&String::from_utf8_lossy(&output.stdout)) {
                Some(repo) => RepoIdentity::GitHub(repo),
                None => RepoIdentity::Unknown,
            }
        }
        _ => RepoIdentity::Unknown,
    }
}

#[derive(Debug, Clone)]
struct ScanState {
    path: PathBuf,
    offset: u64,
    best: Option<PullRequestRef>,
}

/// Incremental per-Session scanner. Owned by one worker thread.
#[derive(Default)]
pub struct PullRequestScanner {
    scans: HashMap<String, ScanState>,
    repos: HashMap<String, RepoIdentity>,
}

impl PullRequestScanner {
    /// Scan each Session's new transcript bytes and update its marker.
    /// Returns the Session ids whose marker changed.
    pub fn scan(&mut self, session_ids: &[String]) -> Vec<String> {
        self.scans.retain(|id, _| session_ids.contains(id));
        let mut changed = Vec::new();
        for id in session_ids {
            if self.scan_one(id) {
                changed.push(id.clone());
            }
        }
        changed
    }

    fn scan_one(&mut self, session_id: &str) -> bool {
        let Some(manifest) = crate::session_host::load_manifest(session_id) else {
            return false;
        };
        let Ok(transcript) = crate::transcripts::resolve_provider_transcript(&manifest) else {
            return false;
        };
        // A cwd match could be another conversation in the same folder.
        if transcript.source == "cwd_match" {
            return false;
        }
        let Ok(len) = std::fs::metadata(&transcript.path).map(|meta| meta.len()) else {
            return false;
        };
        let repo = self
            .repos
            .entry(manifest.cwd.clone())
            .or_insert_with(|| repo_identity(&manifest.cwd))
            .clone();
        let repo = match &repo {
            RepoIdentity::GitHub(repo) => Some(repo.as_str()),
            RepoIdentity::Unknown => None,
        };
        let dir = crate::session_host::session_dir(session_id);
        let previous = self
            .scans
            .get(session_id)
            .filter(|state| state.path == transcript.path && state.offset <= len)
            .cloned();
        let (start, mut best) = match previous {
            Some(state) => (state.offset, state.best),
            // A new conversation (or a worker restart) starts from the
            // marker, so a quiet transcript keeps its PR.
            None => (
                len.saturating_sub(FIRST_SCAN_TAIL_BYTES),
                read_pull_request_marker_in(&dir)
                    .filter(|marker| repo.is_none_or(|r| marker.repo.eq_ignore_ascii_case(r))),
            ),
        };
        if len > start {
            if let Some(text) = read_range(&transcript.path, start, len) {
                if let Some(found) = pick_pull_request(&pull_request_links(&text), repo) {
                    best = Some(found);
                }
            }
        }
        self.scans.insert(
            session_id.to_owned(),
            ScanState {
                path: transcript.path,
                offset: len,
                best: best.clone(),
            },
        );
        let current = read_pull_request_marker_in(&dir);
        match best {
            Some(best) if current.as_ref() != Some(&best) => {
                write_pull_request_marker_in(&dir, &best).is_ok()
            }
            _ => false,
        }
    }
}

fn read_range(path: &Path, start: u64, end: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::with_capacity((end - start) as usize);
    file.take(end - start).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links_in_json_and_prose() {
        let text = r#"{"text":"Created https://github.com/acme/widgets/pull/42\n"} see github.com/acme/widgets/pull/7/files and (https://github.com/Other/x.y/pull/3)"#;
        let links = pull_request_links(text);
        assert_eq!(
            links
                .iter()
                .map(|l| (l.repo.as_str(), l.number))
                .collect::<Vec<_>>(),
            vec![("acme/widgets", 42), ("acme/widgets", 7), ("Other/x.y", 3)]
        );
        assert_eq!(links[0].url, "https://github.com/acme/widgets/pull/42");
    }

    #[test]
    fn ignores_non_pr_links() {
        let text = "github.com/acme/widgets/issues/4 github.com/acme/widgets/pull/ github.com/acme/widgets/pull/12abc github.com/acme/widgets/pulls github.com/acme/widgets/pull/0";
        assert!(pull_request_links(text).is_empty());
    }

    #[test]
    fn picks_the_last_link_of_the_sessions_repo() {
        let links = pull_request_links(
            "github.com/acme/widgets/pull/1 github.com/acme/widgets/pull/2 github.com/other/repo/pull/9",
        );
        assert_eq!(
            pick_pull_request(&links, Some("ACME/widgets"))
                .unwrap()
                .number,
            2
        );
        assert_eq!(pick_pull_request(&links, None).unwrap().number, 9);
        assert!(pick_pull_request(&links, Some("acme/none")).is_none());
    }

    #[test]
    fn parses_github_remotes() {
        for url in [
            "https://github.com/acme/widgets.git\n",
            "https://github.com/acme/widgets",
            "git@github.com:acme/widgets.git",
            "ssh://git@github.com/acme/widgets/",
        ] {
            assert_eq!(
                github_repo_from_remote(url).as_deref(),
                Some("acme/widgets"),
                "{url}"
            );
        }
        assert!(github_repo_from_remote("https://gitlab.com/acme/widgets.git").is_none());
    }

    #[test]
    fn marker_round_trips_and_rejects_junk() {
        let dir = std::env::temp_dir().join(format!("upr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = PullRequestRef {
            url: "https://github.com/acme/widgets/pull/5".into(),
            repo: "acme/widgets".into(),
            number: 5,
        };
        write_pull_request_marker_in(&dir, &marker).unwrap();
        assert_eq!(read_pull_request_marker_in(&dir), Some(marker));
        std::fs::write(
            dir.join(PULL_REQUEST_MARKER),
            r#"{"url":"https://evil.example/x","repo":"a/b","number":1}"#,
        )
        .unwrap();
        assert!(read_pull_request_marker_in(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
