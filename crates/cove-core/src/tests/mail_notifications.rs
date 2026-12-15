//! Notification e-mails (E13.4): who is mailed, the default and the per-class preferences, threading
//! headers, one-click unsubscribe and what never goes into a message. The templates have golden tests in
//! `mail/`; delivery over SMTP is tested in `cove-test`.

use cove_store::ids::{RepoId, UserId};

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, AssigneeChange, CreateComment, CreateIssue, IssueRef, StateReason};
use crate::jobs::{self, JobQuery};
use crate::mail::{
    self, Content, Language, MailPreferences, NotifyEvent, Outgoing, UpdateMailPreferences,
    get_mail_preferences, prepare, update_mail_preferences,
};
use crate::notifications::Reason;
use crate::repos::{Role, Visibility};
use crate::users::{self, UpdatePreferences, UserRef};
use crate::{Actor, PageRequest};

/// The queued `mail.send` jobs, oldest first, as messages.
pub(super) async fn queued(f: &Fixture) -> Vec<Outgoing> {
    let page = jobs::list_jobs(
        f.ctx(),
        &Actor::System,
        JobQuery {
            state: None,
            name: Some(mail::JOB.to_owned()),
        },
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    let mut messages: Vec<(i64, Outgoing)> = page
        .items
        .iter()
        .map(|job| (job.id, serde_json::from_str(&job.payload).unwrap()))
        .collect();
    messages.sort_by_key(|(id, _)| *id);
    messages.into_iter().map(|(_, m)| m).collect()
}

fn notification(m: &Outgoing) -> &mail::NotificationMail {
    match &m.content {
        Content::Notification(n) => n,
        other => panic!("not a notification: {other:?}"),
    }
}

async fn open(f: &Fixture, who: UserId, repo: RepoId, title: &str, body: &str) -> i64 {
    let input = CreateIssue {
        repo: repo.into(),
        title: title.to_owned(),
        body: body.to_owned(),
    };
    let number = issues::create_issue(f.ctx(), &user(who, false), input)
        .await
        .unwrap()
        .number;
    f.settle().await;
    number
}

async fn comment(f: &Fixture, who: UserId, repo: RepoId, number: i64, body: &str) {
    let input = CreateComment {
        issue: IssueRef::new(repo, number),
        body: body.to_owned(),
    };
    issues::create_comment(f.ctx(), &user(who, false), input)
        .await
        .unwrap();
    f.settle().await;
}

async fn prefs(f: &Fixture, who: UserId, change: UpdateMailPreferences) {
    update_mail_preferences(f.ctx(), &user(who, false), change)
        .await
        .unwrap();
}

/// alice owns the public repository `demo`; bob and carol exist.
async fn world() -> (Fixture, crate::repos::Repository, UserId) {
    let f = Fixture::with_mail().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let carol = make_user(&f, "carol").await;
    f.settle().await;
    (f, repo, carol)
}

#[tokio::test]
async fn by_default_only_what_concerns_the_user_is_mailed() {
    let (f, repo, _) = world().await;
    // alice watches her own repository (all activity): the inbox has the entry, mail is off for that class.
    let n = open(&f, f.bob, repo.id, "Crash on start", "It crashes.").await;
    assert!(queued(&f).await.is_empty(), "watching is not mailed by default");

    // alice comments: bob (author, follows) is mailed.
    comment(&f, f.alice, repo.id, n, "Cannot reproduce.").await;
    let mails = queued(&f).await;
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].to, "bob@example.com");
    let m = notification(&mails[0]);
    assert_eq!(m.event, NotifyEvent::Commented);
    assert_eq!(m.reason, Reason::Subscribed);
    assert_eq!(m.repository, "alice/demo");
    assert_eq!(m.number, n);
    assert_eq!(m.title, "Crash on start");
    assert_eq!(m.actor, "alice");
    assert_eq!(m.excerpt.as_deref(), Some("Cannot reproduce."));
    assert!(m.url.contains("/alice/demo/issues/1#comment-"), "{}", m.url);
    assert!(m.unsubscribe_url.contains("/unsubscribe?token="));
}

#[tokio::test]
async fn watching_mail_is_opt_in_and_each_class_has_its_switch() {
    let (f, repo, _) = world().await;
    assert_eq!(
        get_mail_preferences(f.ctx(), &user(f.alice, false))
            .await
            .unwrap(),
        MailPreferences {
            mentions: true,
            participating: true,
            watching: false
        }
    );
    prefs(
        &f,
        f.alice,
        UpdateMailPreferences {
            watching: Some(true),
            ..Default::default()
        },
    )
    .await;
    let n = open(&f, f.bob, repo.id, "New thing", "Body.").await;
    let mails = queued(&f).await;
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].to, "alice@example.com");
    assert_eq!(notification(&mails[0]).event, NotifyEvent::Opened);
    assert_eq!(notification(&mails[0]).reason, Reason::Watching);

    // bob turns the participating class off: alice's comment no longer reaches him by mail, but the
    // inbox keeps it.
    prefs(
        &f,
        f.bob,
        UpdateMailPreferences {
            participating: Some(false),
            ..Default::default()
        },
    )
    .await;
    comment(&f, f.alice, repo.id, n, "A reply.").await;
    assert_eq!(queued(&f).await.len(), 1, "only the first mail");

    // Updating nothing is refused.
    let err = update_mail_preferences(f.ctx(), &user(f.bob, false), Default::default())
        .await
        .unwrap_err();
    assert!(matches!(err, crate::Error::Invalid { .. }));
    // Only the signed-in user themself has them: no inbox for the system or anonymous callers.
    assert!(get_mail_preferences(f.ctx(), &Actor::System).await.is_err());
    assert!(matches!(
        get_mail_preferences(f.ctx(), &Actor::Anonymous).await,
        Err(crate::Error::Unauthenticated)
    ));
}

#[tokio::test]
async fn a_mention_is_mailed_once_as_a_mention() {
    let (f, repo, carol) = world().await;
    let n = open(&f, f.alice, repo.id, "Question", "Anyone?").await;
    // carol follows the thread too.
    comment(&f, carol, repo.id, n, "I wonder as well.").await;
    let before = queued(&f).await.len();
    // bob mentions carol: carol follows the thread AND is mentioned: one mail, the mention.
    comment(&f, f.bob, repo.id, n, "@carol what do you think?").await;
    let new: Vec<_> = queued(&f).await.split_off(before);
    let to_carol: Vec<_> = new.iter().filter(|m| m.to == "carol@example.com").collect();
    assert_eq!(to_carol.len(), 1, "{new:#?}");
    assert_eq!(notification(to_carol[0]).event, NotifyEvent::Mentioned);
    assert_eq!(notification(to_carol[0]).reason, Reason::Mentioned);
    // alice (author, follows) gets the plain comment mail.
    let to_alice: Vec<_> = new.iter().filter(|m| m.to == "alice@example.com").collect();
    assert_eq!(to_alice.len(), 1);
    assert_eq!(notification(to_alice[0]).event, NotifyEvent::Commented);
}

#[tokio::test]
async fn assignments_closes_and_reopens_are_mailed() {
    let (f, repo, carol) = world().await;
    collaborate(&f, repo.id, carol, Role::Write).await;
    let n = open(&f, f.bob, repo.id, "Fix it", "Please.").await;
    issues::add_assignee(
        f.ctx(),
        &user(f.alice, false),
        AssigneeChange {
            issue: IssueRef::new(repo.id, n),
            user: UserRef::Id(carol),
        },
    )
    .await
    .unwrap();
    f.settle().await;
    issues::close_issue(
        f.ctx(),
        &user(f.alice, false),
        IssueRef::new(repo.id, n),
        StateReason::Completed,
    )
    .await
    .unwrap();
    f.settle().await;
    issues::reopen_issue(f.ctx(), &user(f.alice, false), IssueRef::new(repo.id, n))
        .await
        .unwrap();
    f.settle().await;
    let summary: Vec<(String, NotifyEvent)> = queued(&f)
        .await
        .iter()
        .map(|m| (m.to.clone(), notification(m).event))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("carol@example.com".to_owned(), NotifyEvent::Assigned),
            ("bob@example.com".to_owned(), NotifyEvent::Closed),
            ("carol@example.com".to_owned(), NotifyEvent::Closed),
            ("bob@example.com".to_owned(), NotifyEvent::Reopened),
            ("carol@example.com".to_owned(), NotifyEvent::Reopened),
        ]
    );
}

#[tokio::test]
async fn the_language_is_the_users_choice_else_the_instance_default() {
    let (f, repo, carol) = world().await;
    users::update_preferences(
        f.ctx(),
        &user(f.bob, false),
        UpdatePreferences {
            user: UserRef::Id(f.bob),
            language: Some("de".into()),
            theme: None,
            german_address: None,
        },
    )
    .await
    .unwrap();
    let n = open(&f, f.bob, repo.id, "Titel", "Text.").await;
    comment(&f, f.alice, repo.id, n, "Antwort.").await;
    let mails = queued(&f).await;
    assert_eq!(mails[0].language, Language::DE);
    assert!(
        prepare(f.ctx(), &mails[0])
            .text
            .contains("hat Issue #1 kommentiert")
    );
    // carol chose nothing: the instance default.
    comment(&f, carol, repo.id, n, "Same here.").await;
    let to_alice = queued(&f)
        .await
        .into_iter()
        .rev()
        .find(|m| m.to == "alice@example.com")
        .unwrap();
    assert_eq!(to_alice.language, Language::EN);
}

#[tokio::test]
async fn the_form_of_address_is_the_recipients_choice_in_german_mails() {
    let (f, repo, _carol) = world().await;
    let choose = |language: &str, form: &str| UpdatePreferences {
        user: UserRef::Id(f.bob),
        language: Some(language.into()),
        theme: None,
        german_address: Some(form.into()),
    };
    users::update_preferences(f.ctx(), &user(f.bob, false), choose("de", "informal"))
        .await
        .unwrap();
    let n = open(&f, f.bob, repo.id, "Titel", "Text.").await;
    comment(&f, f.alice, repo.id, n, "Antwort.").await;
    let mails = queued(&f).await;
    assert_eq!(mails[0].form.as_deref(), Some("informal"));
    let text = prepare(f.ctx(), &mails[0]).text;
    assert!(text.contains("Du erh\u{e4}ltst dies, weil du"), "{text}");
    assert!(!text.contains("Sie erhalten"), "{text}");
    // The form of a user who chose the formal one, and of one in English: the text of that form / language.
    users::update_preferences(f.ctx(), &user(f.bob, false), choose("de", "formal"))
        .await
        .unwrap();
    comment(&f, f.alice, repo.id, n, "Noch eine Antwort.").await;
    let mails = queued(&f).await;
    let last = mails.last().unwrap();
    assert_eq!(last.form.as_deref(), Some("formal"));
    assert!(prepare(f.ctx(), last).text.contains("Sie erhalten dies"));
    users::update_preferences(f.ctx(), &user(f.bob, false), choose("en", "informal"))
        .await
        .unwrap();
    comment(&f, f.alice, repo.id, n, "Third.").await;
    let last = queued(&f).await.pop().unwrap();
    assert!(prepare(f.ctx(), &last).text.contains("You receive this"));
}

#[tokio::test]
async fn threads_are_threaded_and_no_header_names_another_user() {
    let (f, repo, carol) = world().await;
    prefs(
        &f,
        f.alice,
        UpdateMailPreferences {
            watching: Some(true),
            ..Default::default()
        },
    )
    .await;
    let n = open(&f, f.bob, repo.id, "Thread", "First.").await;
    comment(&f, carol, repo.id, n, "Second.").await;
    comment(&f, f.alice, repo.id, n, "Third.").await;
    let mails = queued(&f).await;
    let prepared: Vec<_> = mails.iter().map(|m| prepare(f.ctx(), m)).collect();
    let opened = prepared
        .iter()
        .find(|p| p.subject.starts_with("[alice/demo]"))
        .unwrap();
    let root = opened.message_id.clone().unwrap();
    assert!(
        root.starts_with("<cove-t") && root.ends_with("@localhost>"),
        "{root}"
    );
    assert_eq!(opened.in_reply_to, None);
    let replies: Vec<_> = prepared
        .iter()
        .filter(|p| p.subject.starts_with("Re: [alice/demo]"))
        .collect();
    // Two comments, each mailed to two people.
    assert_eq!(replies.len(), 4, "{prepared:#?}");
    let mut ids = std::collections::HashSet::new();
    for reply in replies {
        assert_eq!(reply.in_reply_to.as_deref(), Some(root.as_str()));
        assert_eq!(reply.references, vec![root.clone()]);
        ids.insert(reply.message_id.clone().unwrap());
        assert_ne!(reply.message_id.as_deref(), Some(root.as_str()));
        assert!(
            reply
                .list_unsubscribe
                .as_deref()
                .unwrap()
                .contains("/unsubscribe?token=")
        );
        assert!(reply.one_click);
    }
    // One id per event (the same message to different people has the same id), none is the root's.
    assert_eq!(ids.len(), 2);
    // Each message mentions its recipient's address nowhere but in `to`, and no other user's address at all.
    for (mail, p) in mails.iter().zip(&prepared) {
        for other in ["alice@example.com", "bob@example.com", "carol@example.com"] {
            if other != mail.to {
                for field in [&p.subject, &p.text, &p.html] {
                    assert!(!field.contains(other), "{other} in a message to {}", mail.to);
                }
                for id in [&p.message_id, &p.in_reply_to].into_iter().flatten() {
                    assert!(!id.contains(other));
                }
            }
        }
    }
}

#[tokio::test]
async fn the_unsubscribe_token_mutes_exactly_its_thread() {
    let (f, repo, _) = world().await;
    let n = open(&f, f.bob, repo.id, "Noisy", "Body.").await;
    let other = open(&f, f.bob, repo.id, "Quiet", "Body.").await;
    comment(&f, f.alice, repo.id, n, "One.").await;
    let mails = queued(&f).await;
    let url = notification(&mails[0]).unsubscribe_url.clone();
    let token = url.split("token=").nth(1).unwrap().to_owned();

    let target = mail::unsubscribe::describe(f.ctx(), &token).await.unwrap();
    assert_eq!(
        (target.repository.as_str(), target.number, target.muted),
        ("alice/demo", n, false)
    );
    let done = mail::unsubscribe::unsubscribe(f.ctx(), &token).await.unwrap();
    assert!(done.muted);
    // Twice is fine.
    mail::unsubscribe::unsubscribe(f.ctx(), &token).await.unwrap();

    comment(&f, f.alice, repo.id, n, "Two.").await;
    comment(&f, f.alice, repo.id, other, "Elsewhere.").await;
    let mails = queued(&f).await;
    assert_eq!(mails.len(), 2, "one for the first thread, one for the other");
    assert_eq!(notification(&mails[1]).number, other);

    // A forged, changed or unknown token is not found.
    for bad in [
        "".to_owned(),
        "1.1.AAAA".to_owned(),
        token.replacen('.', "9.", 1),
        format!("{token}x"),
    ] {
        assert!(
            matches!(
                mail::unsubscribe::unsubscribe(f.ctx(), &bad).await,
                Err(crate::Error::NotFound)
            ),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn nothing_is_mailed_without_mail_or_to_disabled_accounts() {
    // Mail off: the fan-out works, no job.
    let f = Fixture::with_notifications().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let n = open(&f, f.bob, repo.id, "Quiet", "Body.").await;
    comment(&f, f.alice, repo.id, n, "Hi.").await;
    assert!(queued(&f).await.is_empty());

    // Mail on, bob disabled: no mail to bob.
    let (f, repo, _) = world().await;
    let n = open(&f, f.bob, repo.id, "Thread", "Body.").await;
    users::disable_user(f.ctx(), &Actor::System, UserRef::Id(f.bob))
        .await
        .unwrap();
    comment(&f, f.alice, repo.id, n, "Hello?").await;
    assert!(queued(&f).await.is_empty());
}

#[tokio::test]
async fn the_same_event_never_mails_a_user_twice() {
    let (f, repo, _) = world().await;
    prefs(
        &f,
        f.alice,
        UpdateMailPreferences {
            watching: Some(true),
            ..Default::default()
        },
    )
    .await;
    let n = open(&f, f.bob, repo.id, "Thread", "Body.").await;
    assert_eq!(queued(&f).await.len(), 1);
    // The sink gets the same fan-out again (a retried subscriber): the unique key of the job holds.
    let issue = cove_store::issues::get_by_number(f.ctx().store().reader(), repo.id, n)
        .await
        .unwrap()
        .unwrap();
    let fanout = crate::notifications::Fanout {
        kind: "issue.opened",
        cause: crate::notifications::Cause::Opened,
        repository: repo.id,
        issue: issue.id,
        number: n,
        thread: crate::issues::IssueKind::Issue,
        actor: crate::actor::ActorRef::User { user: f.bob },
        comment: None,
        at: issue.created_at,
        recipients: vec![crate::notifications::NotifiedUser {
            user: f.alice,
            reason: Reason::Watching,
        }],
    };
    mail::notify::deliver(f.ctx(), &fanout).await.unwrap();
    assert_eq!(queued(&f).await.len(), 1);
}
