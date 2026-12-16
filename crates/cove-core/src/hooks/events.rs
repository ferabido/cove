//! The names of hook events and the selection of a hook.
//!
//! The names are Gitea's (`modules/webhook/type.go`, ported, MIT, see THIRD-PARTY-NOTICES.md). A hook
//! chooses events by these names; the group names `issues` (with `issue_assign`, `issue_label`,
//! `issue_milestone`, `issue_comment`), `pull_request` (with the other pull request events) and
//! `pull_request_review` (approved, rejected, comment) stand for their members, as Gitea's API does, and
//! `*` stands for every event. The events cove can send are marked by [`HookEvent::is_sent`]; the other
//! names are accepted so that integrations written for Gitea can create their hooks.

use std::collections::BTreeSet;

/// A hook event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookEvent {
    /// A branch or tag was created.
    Create,
    /// A branch or tag was deleted.
    Delete,
    /// A repository was forked.
    Fork,
    /// Commits were pushed.
    Push,
    /// An issue was opened, closed, reopened, edited or deleted.
    Issues,
    /// An issue was assigned or unassigned.
    IssueAssign,
    /// Labels of an issue changed.
    IssueLabel,
    /// The milestone of an issue changed.
    IssueMilestone,
    /// A comment on an issue.
    IssueComment,
    /// A pull request was opened, closed, reopened, edited or merged.
    PullRequest,
    /// A pull request was assigned or unassigned.
    PullRequestAssign,
    /// Labels of a pull request changed.
    PullRequestLabel,
    /// The milestone of a pull request changed.
    PullRequestMilestone,
    /// A comment on a pull request.
    PullRequestComment,
    /// A review approved a pull request.
    PullRequestReviewApproved,
    /// A review asked for changes.
    PullRequestReviewRejected,
    /// A review commented.
    PullRequestReviewComment,
    /// The head branch of a pull request moved.
    PullRequestSync,
    /// A review was requested.
    PullRequestReviewRequest,
    /// A wiki page changed.
    Wiki,
    /// A repository was created, deleted, renamed or transferred.
    Repository,
    /// A release changed.
    Release,
    /// A package changed.
    Package,
    /// A commit status changed.
    Status,
}

impl HookEvent {
    /// Every event, in Gitea's order.
    pub const ALL: [HookEvent; 24] = [
        Self::Create,
        Self::Delete,
        Self::Fork,
        Self::Push,
        Self::Issues,
        Self::IssueAssign,
        Self::IssueLabel,
        Self::IssueMilestone,
        Self::IssueComment,
        Self::PullRequest,
        Self::PullRequestAssign,
        Self::PullRequestLabel,
        Self::PullRequestMilestone,
        Self::PullRequestComment,
        Self::PullRequestReviewApproved,
        Self::PullRequestReviewRejected,
        Self::PullRequestReviewComment,
        Self::PullRequestSync,
        Self::PullRequestReviewRequest,
        Self::Wiki,
        Self::Repository,
        Self::Release,
        Self::Package,
        Self::Status,
    ];

    /// Gitea's name of the event (`pull_request_review_approved`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Delete => "delete",
            Self::Fork => "fork",
            Self::Push => "push",
            Self::Issues => "issues",
            Self::IssueAssign => "issue_assign",
            Self::IssueLabel => "issue_label",
            Self::IssueMilestone => "issue_milestone",
            Self::IssueComment => "issue_comment",
            Self::PullRequest => "pull_request",
            Self::PullRequestAssign => "pull_request_assign",
            Self::PullRequestLabel => "pull_request_label",
            Self::PullRequestMilestone => "pull_request_milestone",
            Self::PullRequestComment => "pull_request_comment",
            Self::PullRequestReviewApproved => "pull_request_review_approved",
            Self::PullRequestReviewRejected => "pull_request_review_rejected",
            Self::PullRequestReviewComment => "pull_request_review_comment",
            Self::PullRequestSync => "pull_request_sync",
            Self::PullRequestReviewRequest => "pull_request_review_request",
            Self::Wiki => "wiki",
            Self::Repository => "repository",
            Self::Release => "release",
            Self::Package => "package",
            Self::Status => "status",
        }
    }

    /// The event of a name.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|event| event.as_str() == name)
    }

    /// The value of the header `X-Gitea-Event` (also `X-GitHub-Event` and `X-Gogs-Event`): the family of
    /// the event, as Gitea's `HookEventType.Event()` maps it. The full name goes into `X-Gitea-Event-Type`.
    // Ported from Gitea (MIT), modules/webhook/type.go, see THIRD-PARTY-NOTICES.md.
    pub fn family(self) -> &'static str {
        match self {
            Self::Issues | Self::IssueAssign | Self::IssueLabel | Self::IssueMilestone => "issues",
            Self::PullRequest
            | Self::PullRequestAssign
            | Self::PullRequestLabel
            | Self::PullRequestMilestone
            | Self::PullRequestSync
            | Self::PullRequestReviewRequest => "pull_request",
            Self::IssueComment | Self::PullRequestComment => "issue_comment",
            Self::PullRequestReviewApproved => "pull_request_approved",
            Self::PullRequestReviewRejected => "pull_request_rejected",
            Self::PullRequestReviewComment => "pull_request_comment",
            other => other.as_str(),
        }
    }

    /// Whether cove sends this event (the others can be chosen but never fire).
    pub fn is_sent(self) -> bool {
        !matches!(self, Self::Fork | Self::Wiki | Self::Release | Self::Package)
    }

    /// The members of a group name, or the event itself.
    fn expand(name: &str) -> Option<Vec<HookEvent>> {
        use HookEvent as E;
        match name {
            "issues" => Some(vec![
                E::Issues,
                E::IssueAssign,
                E::IssueLabel,
                E::IssueMilestone,
                E::IssueComment,
            ]),
            "pull_request" => Some(vec![
                E::PullRequest,
                E::PullRequestAssign,
                E::PullRequestLabel,
                E::PullRequestMilestone,
                E::PullRequestComment,
                E::PullRequestReviewApproved,
                E::PullRequestReviewRejected,
                E::PullRequestReviewComment,
                E::PullRequestReviewRequest,
                E::PullRequestSync,
            ]),
            "pull_request_review" => Some(vec![
                E::PullRequestReviewApproved,
                E::PullRequestReviewRejected,
                E::PullRequestReviewComment,
            ]),
            other => Self::parse(other).map(|event| vec![event]),
        }
    }
}

/// The events a hook is sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventSelection {
    /// Every event, including later ones.
    pub everything: bool,
    /// The chosen events (groups expanded).
    pub events: BTreeSet<HookEvent>,
}

impl EventSelection {
    /// Reads the names of an input: event names, the group names and `*`. `Err` holds the first name that
    /// is none of them. An empty list selects nothing.
    pub fn parse<S: AsRef<str>>(names: &[S]) -> Result<Self, String> {
        let mut selection = Self::default();
        for name in names {
            let name = name.as_ref().trim();
            if name == "*" {
                selection.everything = true;
                continue;
            }
            match HookEvent::expand(name) {
                Some(events) => selection.events.extend(events),
                None => return Err(name.chars().take(64).collect()),
            }
        }
        Ok(selection)
    }

    /// The stored form: the names, comma separated, in Gitea's order.
    pub fn to_db(&self) -> String {
        self.events
            .iter()
            .map(|event| event.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The selection of a stored row.
    pub fn from_db(everything: bool, events: &str) -> Self {
        Self {
            everything,
            events: events.split(',').filter_map(HookEvent::parse).collect(),
        }
    }

    /// The names as an API shows them: `*` for everything, else the chosen events.
    pub fn names(&self) -> Vec<String> {
        if self.everything {
            return vec!["*".to_owned()];
        }
        self.events
            .iter()
            .map(|event| event.as_str().to_owned())
            .collect()
    }

    /// Whether the hook is sent `event`.
    pub fn wants(&self, event: HookEvent) -> bool {
        self.everything || self.events.contains(&event)
    }
}

/// Whether `name` matches the branch filter `pattern` (`*` any text, `?` one character; an empty pattern
/// and `*` match everything), as Gitea's glob does for branch names.
pub fn branch_matches(pattern: &str, name: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    // Iterative glob matching with backtracking over the last `*`.
    let (mut p, mut n) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) && pattern[p] != '*' {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_families_follow_gitea() {
        for event in HookEvent::ALL {
            assert_eq!(HookEvent::parse(event.as_str()), Some(event));
        }
        assert_eq!(HookEvent::IssueAssign.family(), "issues");
        assert_eq!(HookEvent::PullRequestSync.family(), "pull_request");
        assert_eq!(HookEvent::PullRequestComment.family(), "issue_comment");
        assert_eq!(
            HookEvent::PullRequestReviewApproved.family(),
            "pull_request_approved"
        );
        assert_eq!(
            HookEvent::PullRequestReviewRejected.family(),
            "pull_request_rejected"
        );
        assert_eq!(
            HookEvent::PullRequestReviewComment.family(),
            "pull_request_comment"
        );
        assert_eq!(HookEvent::Push.family(), "push");
    }

    #[test]
    fn groups_expand_and_unknown_names_are_refused() {
        let issues = EventSelection::parse(&["issues"]).unwrap();
        assert!(issues.wants(HookEvent::IssueComment) && issues.wants(HookEvent::IssueLabel));
        assert!(!issues.wants(HookEvent::Push) && !issues.wants(HookEvent::PullRequest));
        let review = EventSelection::parse(&["pull_request_review"]).unwrap();
        assert!(review.wants(HookEvent::PullRequestReviewApproved) && !review.wants(HookEvent::PullRequest));
        assert!(EventSelection::parse(&["*"]).unwrap().wants(HookEvent::Status));
        assert!(!EventSelection::parse::<&str>(&[]).unwrap().wants(HookEvent::Push));
        assert_eq!(EventSelection::parse(&["push", "nope"]), Err("nope".to_owned()));
        let stored = EventSelection::parse(&["push", "create"]).unwrap();
        assert_eq!(stored.to_db(), "create,push");
        assert_eq!(EventSelection::from_db(false, "create,push"), stored);
    }

    #[test]
    fn branch_filters_are_globs() {
        assert!(branch_matches("", "main"));
        assert!(branch_matches("*", "feature/x"));
        assert!(branch_matches("main", "main"));
        assert!(!branch_matches("main", "main2"));
        assert!(branch_matches("release/*", "release/1.0"));
        assert!(!branch_matches("release/*", "hotfix/1"));
        assert!(branch_matches("v?.*", "v1.2"));
        assert!(branch_matches("a*b*c", "aXXbYYc"));
        assert!(!branch_matches("a*b*c", "aXXbYY"));
        assert!(!branch_matches("main", "refs/heads/main"));
    }
}
