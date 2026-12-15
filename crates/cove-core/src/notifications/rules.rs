//! Who is notified by which event: a pure function (E13.1).
//!
//! [`decide`] takes what an event is ([`Cause`]), who caused it and one candidate's [`Interest`] (their
//! watch level on the repository and their subscription to the thread) and says whether, and why, the
//! candidate is notified. It reads nothing and writes nothing; the fan-out (`fanout.rs`) gathers the
//! candidates, applies the read-access rule at that moment and stores the result.
//!
//! | Order | Rule | Result |
//! |---|---|---|
//! | 1 | The candidate caused the event | nobody is notified about what they did themselves |
//! | 2 | The candidate ignores the repository | never, not even when mentioned or assigned |
//! | 3 | The event is a mention or an assignment and names the candidate | notified ([`Reason::Mentioned`], [`Reason::Assigned`]), also when they muted the thread: a direct address overrides a mute |
//! | 4 | The event is a mention or an assignment of somebody else | not notified |
//! | 5 | The candidate muted the thread | never |
//! | 6 | The candidate follows the thread (author, commenter, mentioned, assigned, or chose to) | notified ([`Reason::Subscribed`]) |
//! | 7 | The candidate watches all activity of the repository | notified ([`Reason::Watching`]) |
//! | 8 | otherwise (participating without taking part) | not notified |

use cove_store::ids::UserId;

use super::WatchLevel;

/// What happened, as far as notifications are concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    /// An issue (later a pull request) was opened.
    Opened,
    /// A comment was added.
    Commented,
    /// The thread was closed (later: merged).
    Closed,
    /// The thread was reopened.
    Reopened,
    /// `user` was assigned.
    Assigned {
        /// The assignee.
        user: UserId,
    },
    /// `user` was mentioned.
    Mentioned {
        /// The mentioned user.
        user: UserId,
    },
}

impl Cause {
    /// The user an event addresses directly, if it does.
    pub fn target(self) -> Option<UserId> {
        match self {
            Self::Assigned { user } | Self::Mentioned { user } => Some(user),
            _ => None,
        }
    }
}

/// One candidate: what the user said they want.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interest {
    /// The candidate.
    pub user: UserId,
    /// Their level on the repository (the default is [`WatchLevel::Participating`]).
    pub watch: WatchLevel,
    /// Their subscription to the thread: `Some(true)` follows, `Some(false)` muted, `None` none.
    pub subscription: Option<bool>,
}

impl Interest {
    /// A candidate without any choice: participating, no subscription.
    pub fn plain(user: UserId) -> Self {
        Self {
            user,
            watch: WatchLevel::Participating,
            subscription: None,
        }
    }
}

/// Why a user is notified. In JSON `mentioned`, `assigned`, `subscribed`, `watching`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// They were mentioned.
    Mentioned,
    /// They were assigned.
    Assigned,
    /// They follow the thread.
    Subscribed,
    /// They watch the repository.
    Watching,
}

impl Reason {
    /// The stored and JSON form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mentioned => "mentioned",
            Self::Assigned => "assigned",
            Self::Subscribed => "subscribed",
            Self::Watching => "watching",
        }
    }

    /// The reason named `text`; `None` for any other.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Mentioned, Self::Assigned, Self::Subscribed, Self::Watching]
            .into_iter()
            .find(|reason| reason.as_str() == text)
    }
}

/// A user to notify and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recipient {
    /// The user.
    pub user: UserId,
    /// Why.
    pub reason: Reason,
}

/// Whether the candidate described by `interest` is notified of `cause` caused by `actor`, and why (the
/// table in the module documentation). Whether they may read the thread is not decided here.
pub fn decide(cause: Cause, actor: Option<UserId>, interest: &Interest) -> Option<Reason> {
    if actor == Some(interest.user) {
        return None;
    }
    if interest.watch == WatchLevel::Ignoring {
        return None;
    }
    match cause {
        Cause::Mentioned { user } | Cause::Assigned { user } => {
            // Only the addressed user hears of it.
            let reason = match cause {
                Cause::Mentioned { .. } => Reason::Mentioned,
                _ => Reason::Assigned,
            };
            return (user == interest.user).then_some(reason);
        }
        _ => {}
    }
    match interest.subscription {
        Some(false) => None,
        Some(true) => Some(Reason::Subscribed),
        None if interest.watch == WatchLevel::All => Some(Reason::Watching),
        None => None,
    }
}

/// The recipients among `candidates`, in their order, each once.
pub fn recipients(cause: Cause, actor: Option<UserId>, candidates: &[Interest]) -> Vec<Recipient> {
    let mut seen: Vec<UserId> = Vec::new();
    let mut found = Vec::new();
    for interest in candidates {
        if seen.contains(&interest.user) {
            continue;
        }
        seen.push(interest.user);
        if let Some(reason) = decide(cause, actor, interest) {
            found.push(Recipient {
                user: interest.user,
                reason,
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: i64) -> UserId {
        UserId::new(n)
    }

    const ME: i64 = 1;
    const OTHER: i64 = 2;

    fn interest(watch: WatchLevel, subscription: Option<bool>) -> Interest {
        Interest {
            user: id(OTHER),
            watch,
            subscription,
        }
    }

    use WatchLevel::{All, Ignoring, Participating};

    /// One row of the table: the cause, the candidate's choices, and the expected answer.
    struct Row {
        name: &'static str,
        cause: Cause,
        watch: WatchLevel,
        subscription: Option<bool>,
        expected: Option<Reason>,
    }

    fn rows() -> Vec<Row> {
        let to_other_mention = Cause::Mentioned { user: id(OTHER) };
        let to_other_assign = Cause::Assigned { user: id(OTHER) };
        let to_third_mention = Cause::Mentioned { user: id(3) };
        let to_third_assign = Cause::Assigned { user: id(3) };
        let mut rows = Vec::new();
        let mut add = |name, cause, watch, subscription, expected| {
            rows.push(Row {
                name,
                cause,
                watch,
                subscription,
                expected,
            })
        };
        // Opening a thread: only watchers of everything hear of it (nobody follows it yet).
        add("opened, participating", Cause::Opened, Participating, None, None);
        add(
            "opened, watching all",
            Cause::Opened,
            All,
            None,
            Some(Reason::Watching),
        );
        add("opened, ignoring", Cause::Opened, Ignoring, None, None);
        // Comments, closes and reopens reach followers and watchers.
        for (name, cause) in [
            ("commented", Cause::Commented),
            ("closed", Cause::Closed),
            ("reopened", Cause::Reopened),
        ] {
            add(name, cause, Participating, None, None);
            add(name, cause, Participating, Some(true), Some(Reason::Subscribed));
            add(name, cause, Participating, Some(false), None);
            add(name, cause, All, None, Some(Reason::Watching));
            add(name, cause, All, Some(true), Some(Reason::Subscribed));
            add(name, cause, All, Some(false), None);
            add(name, cause, Ignoring, None, None);
            add(name, cause, Ignoring, Some(true), None);
        }
        // A mention or an assignment names one user.
        add(
            "mentioned, addressed",
            to_other_mention,
            Participating,
            None,
            Some(Reason::Mentioned),
        );
        add(
            "mentioned, addressed and watching",
            to_other_mention,
            All,
            None,
            Some(Reason::Mentioned),
        );
        add(
            "mentioned, addressed but muted",
            to_other_mention,
            Participating,
            Some(false),
            Some(Reason::Mentioned),
        );
        add(
            "mentioned, addressed but ignoring",
            to_other_mention,
            Ignoring,
            None,
            None,
        );
        add(
            "mentioned somebody else, following",
            to_third_mention,
            Participating,
            Some(true),
            None,
        );
        add(
            "mentioned somebody else, watching",
            to_third_mention,
            All,
            None,
            None,
        );
        add(
            "assigned, addressed",
            to_other_assign,
            Participating,
            None,
            Some(Reason::Assigned),
        );
        add(
            "assigned, addressed but muted",
            to_other_assign,
            All,
            Some(false),
            Some(Reason::Assigned),
        );
        add(
            "assigned, addressed but ignoring",
            to_other_assign,
            Ignoring,
            Some(true),
            None,
        );
        add(
            "assigned somebody else, following",
            to_third_assign,
            Participating,
            Some(true),
            None,
        );
        rows
    }

    #[test]
    fn who_is_notified_by_which_event() {
        let actor = Some(id(ME));
        for row in rows() {
            let got = decide(row.cause, actor, &interest(row.watch, row.subscription));
            assert_eq!(
                got, row.expected,
                "{}: {:?} watch {:?} subscription {:?}",
                row.name, row.cause, row.watch, row.subscription
            );
        }
    }

    #[test]
    fn nobody_is_notified_about_their_own_actions() {
        for row in rows() {
            // The same table with the candidate being the actor: nobody hears of what they did.
            let me = Interest {
                user: id(ME),
                watch: row.watch,
                subscription: row.subscription,
            };
            let cause = match row.cause {
                Cause::Mentioned { .. } => Cause::Mentioned { user: id(ME) },
                Cause::Assigned { .. } => Cause::Assigned { user: id(ME) },
                other => other,
            };
            assert_eq!(decide(cause, Some(id(ME)), &me), None, "{}", row.name);
        }
    }

    #[test]
    fn an_event_without_a_user_actor_notifies_everyone_it_concerns() {
        // The server (or an account that is gone) caused it: nobody is excluded as the actor.
        let followers = [interest(Participating, Some(true))];
        assert_eq!(
            recipients(Cause::Closed, None, &followers),
            [Recipient {
                user: id(OTHER),
                reason: Reason::Subscribed
            }]
        );
    }

    #[test]
    fn recipients_lists_each_user_once_in_order() {
        let candidates = [
            Interest {
                user: id(5),
                watch: All,
                subscription: None,
            },
            Interest {
                user: id(ME),
                watch: All,
                subscription: Some(true),
            },
            Interest {
                user: id(5),
                watch: Participating,
                subscription: Some(true),
            },
            Interest {
                user: id(4),
                watch: Participating,
                subscription: Some(true),
            },
            Interest::plain(id(6)),
        ];
        let got = recipients(Cause::Commented, Some(id(ME)), &candidates);
        assert_eq!(
            got,
            [
                Recipient {
                    user: id(5),
                    reason: Reason::Watching
                },
                Recipient {
                    user: id(4),
                    reason: Reason::Subscribed
                },
            ]
        );
    }

    #[test]
    fn reasons_round_trip_through_their_text() {
        for reason in [
            Reason::Mentioned,
            Reason::Assigned,
            Reason::Subscribed,
            Reason::Watching,
        ] {
            assert_eq!(Reason::parse(reason.as_str()), Some(reason));
        }
        assert_eq!(Reason::parse("other"), None);
    }
}
