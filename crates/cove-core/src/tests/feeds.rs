//! Atom and RSS feeds (E17.9): permission, content and well-formed XML.

use super::repos::{Fixture, user};
use crate::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use crate::feeds::{self, Feed, render_atom, render_rss};
use crate::issues::{self, CreateIssue};
use crate::releases::{self, CreateRelease};
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Error};
use cove_store::Timestamp;
use cove_store::ids::RepoId;

/// A small well-formedness check: balanced tags, only known entities, no raw `<` or `&` in text, one root.
pub(crate) fn assert_well_formed(xml: &str) {
    let mut stack: Vec<String> = Vec::new();
    let mut roots = 0;
    let mut rest = xml;
    assert!(rest.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>"));
    rest = rest.split_once("?>").unwrap().1;
    while let Some(i) = rest.find(['<', '&']) {
        if rest.as_bytes()[i] == b'&' {
            let end = rest[i..].find(';').expect("an entity ends");
            let name = &rest[i + 1..i + end];
            assert!(
                ["amp", "lt", "gt", "quot", "apos"].contains(&name),
                "entity {name}"
            );
            rest = &rest[i + end + 1..];
            continue;
        }
        let tag_end = rest[i..].find('>').expect("a tag ends") + i;
        let tag = &rest[i + 1..tag_end];
        assert!(!tag.contains('<'), "raw < inside a tag: {tag}");
        // Attribute values may hold entities but no raw `&`.
        if let Some(close) = tag.strip_prefix('/') {
            assert_eq!(stack.pop().as_deref(), Some(close), "closing {close}");
        } else {
            let name = tag.split([' ', '/']).next().unwrap().to_owned();
            for part in tag.split('&').skip(1) {
                let entity = part.split(';').next().unwrap();
                assert!(
                    ["amp", "lt", "gt", "quot", "apos"].contains(&entity),
                    "entity {entity} in {tag}"
                );
            }
            if stack.is_empty() {
                roots += 1;
            }
            if !tag.ends_with('/') {
                stack.push(name);
            }
        }
        rest = &rest[tag_end + 1..];
    }
    assert!(stack.is_empty(), "unclosed {stack:?}");
    assert_eq!(roots, 1);
}

async fn commit(f: &Fixture, who: &Actor, repo: RepoId, text: &str) {
    code_write::commit_files(
        f.ctx(),
        who,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".to_owned(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text(text.to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "Fix <b>&amp;</b> \"quotes\"".to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
}

#[test]
fn texts_are_escaped_and_dates_are_rfc822() {
    let feed = Feed {
        title: "a <b> & \"c\" 'd'".into(),
        subtitle: "x\u{1}y".into(),
        link: "http://h/?a=1&b=2".into(),
        self_link: "http://h/x.atom".into(),
        id: "tag:x".into(),
        updated: Timestamp::from_unix_millis(1_797_508_800_000),
        entries: Vec::new(),
    };
    let atom = render_atom(&feed);
    assert_well_formed(&atom);
    assert!(atom.contains("a &lt;b&gt; &amp; &quot;c&quot; &apos;d&apos;"));
    assert!(
        atom.contains("<subtitle>xy</subtitle>"),
        "control characters are dropped"
    );
    assert!(atom.contains("<updated>2026-12-17T12:00:00.000Z</updated>"));
    let rss = render_rss(&feed);
    assert_well_formed(&rss);
    assert!(rss.contains("<lastBuildDate>Thu, 17 Dec 2026 12:00:00 +0000</lastBuildDate>"));
    assert!(rss.contains("href=\"http://h/x.rss\""));
}

#[tokio::test]
async fn repository_feeds_list_commits_releases_and_issues_within_the_read_permission() {
    let f = Fixture::new().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let repo = f.create(f.alice, "demo", Visibility::Public).await.id;
    let secret = f.create(f.alice, "secret", Visibility::Private).await.id;
    let r = RepoRef::name("alice", "demo");

    // No commits yet: an empty but valid feed.
    let empty = feeds::commits_feed(f.ctx(), &Actor::Anonymous, r.clone(), None)
        .await
        .unwrap();
    assert!(empty.entries.is_empty());
    assert_well_formed(&render_atom(&empty));

    code_write::commit_files(
        f.ctx(),
        &alice,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".to_owned(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("one\n".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "first".to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    commit(&f, &alice, repo, "two\n").await;

    let commits = feeds::commits_feed(f.ctx(), &Actor::Anonymous, r.clone(), None)
        .await
        .unwrap();
    assert_eq!(commits.entries.len(), 2);
    assert_eq!(commits.entries[0].title, "Fix <b>&amp;</b> \"quotes\"");
    assert!(commits.entries[0].link.contains("/alice/demo/commit/"));
    let (atom, rss) = (render_atom(&commits), render_rss(&commits));
    assert_well_formed(&atom);
    assert_well_formed(&rss);
    assert!(atom.contains("Fix &lt;b&gt;&amp;amp;&lt;/b&gt; &quot;quotes&quot;"));

    releases::create_release(
        f.ctx(),
        &alice,
        CreateRelease {
            repo: r.clone(),
            tag_name: "v1.0".into(),
            target: None,
            title: Some("One & only".into()),
            body: Some("notes <x>".into()),
            draft: false,
            prerelease: false,
        },
    )
    .await
    .unwrap();
    releases::create_release(
        f.ctx(),
        &alice,
        CreateRelease {
            repo: r.clone(),
            tag_name: "v2.0".into(),
            target: None,
            title: None,
            body: None,
            draft: true,
            prerelease: false,
        },
    )
    .await
    .unwrap();
    let rel = feeds::releases_feed(f.ctx(), &Actor::Anonymous, r.clone())
        .await
        .unwrap();
    assert_eq!(rel.entries.len(), 1, "drafts stay out of the feed");
    assert_eq!(rel.entries[0].title, "One & only");
    assert!(rel.entries[0].link.ends_with("/alice/demo/releases/tag/v1.0"));
    assert_well_formed(&render_atom(&rel));
    assert_well_formed(&render_rss(&rel));

    issues::create_issue(
        f.ctx(),
        &bob,
        CreateIssue {
            repo: repo.into(),
            title: "Broken & <odd>".into(),
            body: "body".into(),
        },
    )
    .await
    .unwrap();
    let list = feeds::issues_feed(f.ctx(), &Actor::Anonymous, r.clone())
        .await
        .unwrap();
    assert_eq!(
        (list.entries.len(), list.entries[0].title.as_str()),
        (1, "#1 Broken & <odd>")
    );
    assert_eq!(list.entries[0].author.as_deref(), Some("bob"));
    assert_well_formed(&render_atom(&list));

    // The private repository has no feed for strangers.
    let hidden = RepoRef::name("alice", "secret");
    for result in [
        feeds::commits_feed(f.ctx(), &bob, hidden.clone(), None)
            .await
            .map(|_| ()),
        feeds::releases_feed(f.ctx(), &Actor::Anonymous, hidden.clone())
            .await
            .map(|_| ()),
        feeds::issues_feed(f.ctx(), &bob, hidden.clone())
            .await
            .map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(Error::NotFound | Error::Unauthenticated)),
            "{result:?}"
        );
    }
    let _ = secret;
    assert!(feeds::issues_feed(f.ctx(), &alice, hidden).await.is_ok());
}

#[tokio::test]
async fn the_account_feed_shows_the_activity_a_viewer_may_see() {
    let f = Fixture::new().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    f.create(f.alice, "open", Visibility::Public).await;
    f.create(f.alice, "closed", Visibility::Private).await;
    let own = feeds::account_feed(f.ctx(), &alice, "alice").await.unwrap();
    assert_eq!(own.entries.len(), 2);
    let seen = feeds::account_feed(f.ctx(), &bob, "alice").await.unwrap();
    assert_eq!(seen.entries.len(), 1);
    assert!(seen.entries[0].title.contains("alice/open"));
    assert_well_formed(&render_atom(&seen));
    assert_well_formed(&render_rss(&seen));
    assert!(matches!(
        feeds::account_feed(f.ctx(), &bob, "nobody").await,
        Err(Error::NotFound)
    ));
}
