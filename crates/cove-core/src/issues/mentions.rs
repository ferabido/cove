//! Mentions (E10.6): `@name` in the body of an issue or in a comment.
//!
//! [`extract_mentions`] finds the names in a text. When a body or comment is written or edited, the
//! services resolve the names and store the users who **exist, are active and may read the issue** (a
//! mention of anyone else neither links nor notifies, and is not stored). The rows serve the "mentioned"
//! filters of the issue lists (`cove_store::issue_links::push_mentioning`); a user mentioned in a text
//! for the first time (also after an edit that adds them) gets [`Event::UserMentioned`], which
//! notifications will listen to. Mentioning oneself is not stored and publishes nothing. An edit rewrites
//! the stored mentions of its text; deleting a comment removes its mentions.
//!
//! [`resolve_mentions`] tells interfaces which names of a text to render as links.

use cove_store::Timestamp;
use cove_store::ids::{CommentId, IssueId, UserId};
use cove_store::issue_links as links;
use cove_store::repos::RepoRow;
use cove_store::users as user_store;

use super::{IssueRef, IssueUser, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::{Event, IssueChange, UserMentioned};
use crate::repos::Unit;
use crate::repos::access::{self, Db, Wanted};
use crate::uow::UnitOfWork;
use crate::users::{NAME_MAX_LEN, UserState};

/// The most names taken from one text; the rest is ignored.
pub const MENTIONS_MAX: usize = 32;

/// The user names mentioned in `text` (Markdown), without the `@`, in order of first appearance, compared
/// without regard to case (the first spelling is kept), at most [`MENTIONS_MAX`].
///
/// A mention is `@name` (ASCII letters, digits, `-`, `_`, `.`; a trailing `.` or `-` is punctuation)
/// at the start of a line or after white space, `(` or `[`, and before white space, the end, or one of
/// `:,;?!)]}`. Not found in: code spans (a backtick run up to the next run of the same length on the same
/// line), fenced code blocks (``` or ~~~), indented code blocks (four spaces or a tab after a blank line
/// or at the start), after a backslash, in an address (`a@b.example`) or a path (`x/@y`).
pub fn extract_mentions(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut previous_blank = true;
    let mut indented_code = false;
    for line in text.lines() {
        let blank = line.trim().is_empty();
        let indent = indentation(line);
        let rest = line.trim_start_matches([' ', '\t']);
        if let Some((mark, length)) = fence {
            let run = rest.chars().take_while(|c| *c == mark).count();
            if indent < 4 && run >= length && rest[run..].trim().is_empty() {
                fence = None;
            }
            previous_blank = false;
            continue;
        }
        if indent < 4 {
            let mark = rest.chars().next().filter(|c| *c == '`' || *c == '~');
            if let Some(mark) = mark {
                let run = rest.chars().take_while(|c| *c == mark).count();
                if run >= 3 && !(mark == '`' && rest[run..].contains('`')) {
                    fence = Some((mark, run));
                    previous_blank = false;
                    continue;
                }
            }
        }
        if blank {
            previous_blank = true;
            continue;
        }
        if indent >= 4 && (previous_blank || indented_code) {
            indented_code = true;
            previous_blank = false;
            continue;
        }
        indented_code = false;
        previous_blank = false;
        scan_line(line, &mut names);
        if names.len() >= MENTIONS_MAX {
            break;
        }
    }
    names.truncate(MENTIONS_MAX);
    names
}

/// The width of the leading white space of a line, a tab counting four.
fn indentation(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Adds the mentions of one line (outside code spans) to `names`.
fn scan_line(line: &str, names: &mut Vec<String>) {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '`' => {
                let run = chars[i..].iter().take_while(|c| **c == '`').count();
                i += run;
                // A span closes with a run of the same length; without one the backticks are text.
                let mut j = i;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let closing = chars[j..].iter().take_while(|c| **c == '`').count();
                        if closing == run {
                            i = j + closing;
                            break;
                        }
                        j += closing;
                    } else {
                        j += 1;
                    }
                }
            }
            '@' => {
                let before_ok = i == 0 || chars[i - 1].is_whitespace() || matches!(chars[i - 1], '(' | '[');
                let start = i + 1;
                let mut end = start;
                while end < chars.len()
                    && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '-' | '_' | '.'))
                {
                    end += 1;
                }
                // Trailing `.` and `-` are punctuation.
                let mut stop = end;
                while stop > start && matches!(chars[stop - 1], '.' | '-') {
                    stop -= 1;
                }
                let after_ok = chars.get(stop).is_none_or(|c| {
                    c.is_whitespace()
                        || matches!(c, ':' | ',' | ';' | '?' | '!' | ')' | ']' | '}' | '.' | '-')
                });
                let name: String = chars[start..stop].iter().collect();
                if before_ok
                    && after_ok
                    && !name.is_empty()
                    && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                    && name.chars().count() <= NAME_MAX_LEN
                    && !names.iter().any(|known| known.eq_ignore_ascii_case(&name))
                {
                    names.push(name);
                }
                i = end.max(i + 1);
            }
            _ => i += 1,
        }
    }
}

/// One text of an issue whose mentions are recorded.
pub(super) struct Text<'a> {
    /// The issue.
    pub(super) issue: IssueId,
    /// Its number.
    pub(super) number: i64,
    /// The unit of the issue's kind.
    pub(super) unit: Unit,
    /// The comment; `None`: the body of the issue.
    pub(super) comment: Option<CommentId>,
    /// The text.
    pub(super) text: &'a str,
    /// Who wrote it (not notified about their own mention).
    pub(super) author: Option<UserId>,
    /// The text was edited: the earlier mentions go first.
    pub(super) replace: bool,
}

/// Resolves and stores the mentions of one text of an issue of `repo`, inside a command. Publishes
/// [`Event::UserMentioned`] for the users who were not mentioned in this text before.
pub(super) async fn record_mentions(uow: &mut UnitOfWork, repo: &RepoRow, t: &Text<'_>) -> Result<(), Error> {
    let names = extract_mentions(t.text);
    let before: Vec<UserId> = if t.replace {
        links::mentioned_in(uow.tx(), t.issue, t.comment).await?
    } else {
        Vec::new()
    };
    if !before.is_empty() {
        links::clear_mentions(uow.tx(), t.issue, t.comment).await?;
    }
    let now = uow.now();
    for name in names {
        let Some(user) = user_store::get_by_lower_name(uow.tx(), &name.to_ascii_lowercase()).await? else {
            continue;
        };
        if Some(user.id) == t.author
            || UserState::from_db(&user.state)? == UserState::Disabled
            || !access::user_may(
                Db::Tx(uow.tx()),
                repo,
                user.id,
                user.is_admin,
                Wanted::read(t.unit),
            )
            .await?
        {
            continue;
        }
        store_mention(uow, t.issue, t.comment, user.id, now).await?;
        if !before.contains(&user.id) {
            let change = IssueChange::new(repo.id, t.issue, t.number);
            uow.publish(Event::UserMentioned(UserMentioned::new(
                change, t.comment, user.id,
            )));
        }
    }
    Ok(())
}

async fn store_mention(
    uow: &mut UnitOfWork,
    issue: IssueId,
    comment: Option<CommentId>,
    user: UserId,
    now: Timestamp,
) -> Result<(), Error> {
    links::add_mention(uow.tx(), issue, comment, user, now).await?;
    Ok(())
}

/// The users `text` mentions who can be linked: they exist, are active and may read the issue `issue`.
/// What the actor may do is the same as for reading the issue (whoever may read it may ask).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the issue).
pub async fn resolve_mentions(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    text: &str,
) -> Result<Vec<IssueUser>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, _row, kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let mut found = Vec::new();
    for name in extract_mentions(text) {
        let Some(user) =
            user_store::get_by_lower_name(ctx.store().reader(), &name.to_ascii_lowercase()).await?
        else {
            continue;
        };
        if UserState::from_db(&user.state)? == UserState::Disabled
            || !access::user_may(
                Db::Reader(ctx.store()),
                granted.row(),
                user.id,
                user.is_admin,
                Wanted::read(kind.unit()),
            )
            .await?
        {
            continue;
        }
        found.push(IssueUser {
            id: user.id,
            name: user.name,
            display_name: user.display_name,
        });
    }
    Ok(found)
}
