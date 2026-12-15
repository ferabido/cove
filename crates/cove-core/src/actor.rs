//! Who acts: [`Actor`], the token scopes ([`Scopes`]) and [`ActorRef`], the identity recorded in events.
//!
//! Every service takes an `&Actor`. Actors of users and tokens are made only by this crate (when a
//! password, a token or a session is checked), so an interface cannot claim more than it was given:
//! interfaces pass [`Actor::Anonymous`] or the actor a service returned to them. [`Actor::System`] is for
//! the server itself (jobs, hooks) and for local administration on the machine (the command line).

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use crate::error::Error;
use cove_store::ids::{RepoId, SshKeyId, TokenId, UserId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Who acts in a service call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    /// Nobody signed in. Sees public things only.
    Anonymous,
    /// A signed-in user (a browser session, an OAuth grant).
    User(UserActor),
    /// A user acting through an access token: limited by the token's scopes, read-only flag and
    /// repository restriction.
    Token(TokenActor),
    /// The server itself: jobs, hooks and local administration on the machine. Allowed everything.
    System,
    /// An SSH deploy key (E05.7): reads, or reads and pushes, the code of the one repository it is bound to
    /// and nothing else. Only the SSH login makes it.
    DeployKey(DeployKeyActor),
}

/// An SSH deploy key, as an [`Actor`]: bound to one repository, read-only or read-write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeployKeyActor {
    key: SshKeyId,
    repository: RepoId,
    write: bool,
}

impl DeployKeyActor {
    pub(crate) fn new(key: SshKeyId, repository: RepoId, write: bool) -> Self {
        Self {
            key,
            repository,
            write,
        }
    }

    /// The key.
    pub fn key(&self) -> SshKeyId {
        self.key
    }

    /// The one repository the key is bound to.
    pub fn repository(&self) -> RepoId {
        self.repository
    }

    /// Whether the key may push (else it only reads).
    pub fn can_write(&self) -> bool {
        self.write
    }
}

/// A signed-in user, as an [`Actor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserActor {
    id: UserId,
    is_admin: bool,
}

impl UserActor {
    pub(crate) fn new(id: UserId, is_admin: bool) -> Self {
        Self { id, is_admin }
    }

    /// The user.
    pub fn id(&self) -> UserId {
        self.id
    }

    /// Whether the user is an administrator of the instance.
    pub fn is_admin(&self) -> bool {
        self.is_admin
    }
}

/// A user acting through an access token, as an [`Actor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenActor {
    user: UserId,
    is_admin: bool,
    token: TokenId,
    scopes: Scopes,
    repositories: Option<Arc<[RepoId]>>,
    read_only: bool,
}

impl TokenActor {
    /// Made when a token is resolved ([`tokens::authenticate_token`](crate::tokens::authenticate_token)).
    pub(crate) fn new(
        user: UserId,
        is_admin: bool,
        token: TokenId,
        scopes: Scopes,
        repositories: Option<Arc<[RepoId]>>,
        read_only: bool,
    ) -> Self {
        Self {
            user,
            is_admin,
            token,
            scopes,
            repositories,
            read_only,
        }
    }

    /// The user the token belongs to.
    pub fn user(&self) -> UserId {
        self.user
    }

    /// Whether that user is an administrator of the instance.
    pub fn is_admin(&self) -> bool {
        self.is_admin
    }

    /// The token.
    pub fn token(&self) -> TokenId {
        self.token
    }

    /// The token's scopes.
    pub fn scopes(&self) -> Scopes {
        self.scopes
    }

    /// The repositories the token is restricted to; `None` when it is not restricted.
    pub fn repositories(&self) -> Option<&[RepoId]> {
        self.repositories.as_deref()
    }

    /// Whether the token may only read, whatever its scopes say.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Whether the token's scopes and read-only flag allow `access` to `category`. This is only the
    /// token's part of a decision: the permission helper of each domain combines it with the user's own
    /// rights.
    pub(crate) fn permits(&self, category: ScopeCategory, access: Access) -> bool {
        !(self.read_only && access == Access::Write) && self.scopes.allows(category, access)
    }

    /// Whether the repository restriction admits `repo`.
    pub(crate) fn admits_repository(&self, repo: RepoId) -> bool {
        self.repositories.as_ref().is_none_or(|list| list.contains(&repo))
    }
}

impl Actor {
    /// The identity of the actor, as recorded in events.
    pub fn reference(&self) -> ActorRef {
        match self {
            Self::Anonymous => ActorRef::Anonymous,
            Self::System => ActorRef::System,
            Self::User(user) => ActorRef::User { user: user.id },
            Self::Token(token) => ActorRef::Token {
                user: token.user,
                token: token.token,
            },
            Self::DeployKey(key) => ActorRef::DeployKey { key: key.key },
        }
    }

    /// The user behind the actor, if there is one.
    pub fn user_id(&self) -> Option<UserId> {
        self.reference().user()
    }

    /// Whether the actor may only read: a token with the read-only flag. Users, `System` and anonymous
    /// actors are not limited this way (anonymous actors can only read anyway, by their permissions).
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::Token(token) => token.read_only,
            Self::DeployKey(key) => !key.write,
            _ => false,
        }
    }

    /// Enforcement helper for services: `Ok` when the actor's token (if it is one) has `scope`.
    ///
    /// Users and `System` are not limited by scopes and pass. A token needs the scope (`write:x` implies
    /// `read:x`, `all` implies everything) and, for any write scope, must not be read-only. Services call
    /// this for the token's part of a decision; the user's own rights are checked by the domain's
    /// permission helper.
    ///
    /// Errors: `Unauthenticated` for [`Actor::Anonymous`], `Forbidden` for a token without the scope.
    pub fn require_scope(&self, scope: Scope) -> Result<(), Error> {
        match self {
            Self::Anonymous => Err(Error::Unauthenticated),
            Self::User(_) | Self::System => Ok(()),
            // A deploy key has no scopes: it is never admitted where a scope is asked for.
            Self::DeployKey(_) => Err(Error::Forbidden),
            Self::Token(token) => {
                let allowed = match scope {
                    Scope::All => !token.read_only && token.scopes == Scopes::ALL,
                    Scope::Category(access, category) => token.permits(category, access),
                };
                if allowed { Ok(()) } else { Err(Error::Forbidden) }
            }
        }
    }

    /// Whether the actor's repository restriction admits `repo`: `false` only for a token restricted to
    /// other repositories. This is only the restriction; whether the actor may see or change the
    /// repository is the repository permission helper's decision.
    pub fn may_access_repository(&self, repo: RepoId) -> bool {
        match self {
            Self::Token(token) => token.admits_repository(repo),
            Self::DeployKey(key) => key.repository == repo,
            Self::Anonymous | Self::User(_) | Self::System => true,
        }
    }
}

/// Who caused something, as recorded in events (and later in the audit trail): the identity of an actor
/// without its permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActorRef {
    /// Nobody signed in.
    Anonymous,
    /// The server itself: jobs, hooks, local administration on the machine.
    System,
    /// A signed-in user.
    User {
        /// The user.
        user: UserId,
    },
    /// A user acting through an access token.
    Token {
        /// The user the token belongs to.
        user: UserId,
        /// The token.
        token: TokenId,
    },
    /// An SSH deploy key.
    DeployKey {
        /// The key.
        key: SshKeyId,
    },
}

impl ActorRef {
    /// The user behind the actor, if there is one.
    pub fn user(&self) -> Option<UserId> {
        match *self {
            Self::User { user } | Self::Token { user, .. } => Some(user),
            Self::Anonymous | Self::System | Self::DeployKey { .. } => None,
        }
    }
}

/// The level of access a scope grants. `Write` implies `Read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Access {
    /// Read.
    Read,
    /// Read and write.
    Write,
}

/// A category of token scopes, with Gitea's names (so the REST API can reuse them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScopeCategory {
    /// `activitypub`
    ActivityPub,
    /// `admin`: administration of the instance (also needs an administrator).
    Admin,
    /// `issue`: issues and pull request conversations.
    Issue,
    /// `misc`: miscellaneous endpoints (Markdown rendering, version, ...).
    Misc,
    /// `notification`
    Notification,
    /// `organization`: organizations and teams.
    Organization,
    /// `package`: the package registry.
    Package,
    /// `repository`: repositories and their git data.
    Repository,
    /// `user`: the own account and other users' profiles.
    User,
}

impl ScopeCategory {
    /// Every category, in the order of their names.
    pub const ALL: [ScopeCategory; 9] = [
        Self::ActivityPub,
        Self::Admin,
        Self::Issue,
        Self::Misc,
        Self::Notification,
        Self::Organization,
        Self::Package,
        Self::Repository,
        Self::User,
    ];

    /// The name in scope strings: `repository` in `read:repository`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActivityPub => "activitypub",
            Self::Admin => "admin",
            Self::Issue => "issue",
            Self::Misc => "misc",
            Self::Notification => "notification",
            Self::Organization => "organization",
            Self::Package => "package",
            Self::Repository => "repository",
            Self::User => "user",
        }
    }

    fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

/// One scope as written: `all`, `read:<category>` or `write:<category>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// `all`: write access to every category.
    All,
    /// `read:<category>` or `write:<category>`.
    Category(Access, ScopeCategory),
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Category(Access::Read, category) => write!(f, "read:{}", category.as_str()),
            Self::Category(Access::Write, category) => write!(f, "write:{}", category.as_str()),
        }
    }
}

impl FromStr for Scope {
    type Err = ScopeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text == "all" {
            return Ok(Self::All);
        }
        let unknown = || ScopeError {
            scope: text.to_owned(),
        };
        let (access, name) = text.split_once(':').ok_or_else(unknown)?;
        let access = match access {
            "read" => Access::Read,
            "write" => Access::Write,
            _ => return Err(unknown()),
        };
        let category = ScopeCategory::ALL
            .into_iter()
            .find(|c| c.as_str() == name)
            .ok_or_else(unknown)?;
        Ok(Self::Category(access, category))
    }
}

/// A scope string names no known scope.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown scope {scope:?}")]
pub struct ScopeError {
    /// The unknown scope as given.
    pub scope: String,
}

/// A set of scopes, normalized: `write:x` implies `read:x`, `all` implies write access to everything.
///
/// The text form is Gitea's: scopes separated by commas, `all` or the strongest scope per category in the
/// order of [`ScopeCategory::ALL`] (`write:issue,read:repository`). Parsing ignores spaces and empty
/// items and accepts redundant scopes; equal sets have equal text.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Scopes {
    read: u16,
    write: u16,
}

impl Scopes {
    /// No scope at all: such a token can do nothing.
    pub const NONE: Scopes = Scopes { read: 0, write: 0 };

    const FULL: u16 = (1 << ScopeCategory::ALL.len()) - 1;

    /// `all`.
    pub const ALL: Scopes = Scopes {
        read: Self::FULL,
        write: Self::FULL,
    };

    /// Parses Gitea's comma-separated form.
    pub fn parse(text: &str) -> Result<Scopes, ScopeError> {
        text.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(Scope::from_str)
            .collect()
    }

    /// Adds a scope.
    pub fn insert(&mut self, scope: Scope) {
        match scope {
            Scope::All => *self = Self::ALL,
            Scope::Category(Access::Read, category) => self.read |= category.bit(),
            Scope::Category(Access::Write, category) => {
                self.read |= category.bit();
                self.write |= category.bit();
            }
        }
    }

    /// Whether the set grants `access` to `category`.
    pub fn allows(&self, category: ScopeCategory, access: Access) -> bool {
        let mask = match access {
            Access::Read => self.read,
            Access::Write => self.write,
        };
        mask & category.bit() != 0
    }

    /// Whether every access `other` grants is also granted by this set.
    pub fn contains(&self, other: Scopes) -> bool {
        other.read & !self.read == 0 && other.write & !self.write == 0
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.read == 0
    }

    /// The normalized scopes: `[All]`, or the strongest scope of each category that has one.
    pub fn to_vec(&self) -> Vec<Scope> {
        if *self == Self::ALL {
            return vec![Scope::All];
        }
        ScopeCategory::ALL
            .into_iter()
            .filter_map(|category| {
                if self.allows(category, Access::Write) {
                    Some(Scope::Category(Access::Write, category))
                } else if self.allows(category, Access::Read) {
                    Some(Scope::Category(Access::Read, category))
                } else {
                    None
                }
            })
            .collect()
    }
}

impl FromIterator<Scope> for Scopes {
    fn from_iter<I: IntoIterator<Item = Scope>>(iter: I) -> Self {
        let mut scopes = Scopes::NONE;
        for scope in iter {
            scopes.insert(scope);
        }
        scopes
    }
}

impl fmt::Display for Scopes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, scope) in self.to_vec().into_iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            write!(f, "{scope}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Scopes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Scopes({self})")
    }
}

impl FromStr for Scopes {
    type Err = ScopeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl Serialize for Scopes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Scopes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_names_follow_gitea() {
        let names: Vec<String> = ScopeCategory::ALL
            .into_iter()
            .flat_map(|c| {
                [
                    Scope::Category(Access::Read, c).to_string(),
                    Scope::Category(Access::Write, c).to_string(),
                ]
            })
            .collect();
        assert_eq!(
            names,
            [
                "read:activitypub",
                "write:activitypub",
                "read:admin",
                "write:admin",
                "read:issue",
                "write:issue",
                "read:misc",
                "write:misc",
                "read:notification",
                "write:notification",
                "read:organization",
                "write:organization",
                "read:package",
                "write:package",
                "read:repository",
                "write:repository",
                "read:user",
                "write:user",
            ]
        );
        for name in &names {
            assert_eq!(name.parse::<Scope>().unwrap().to_string(), *name);
        }
        assert_eq!("all".parse::<Scope>().unwrap(), Scope::All);
    }

    #[test]
    fn write_implies_read_and_all_implies_everything() {
        let scopes = Scopes::parse("write:repository, read:user").unwrap();
        assert!(scopes.allows(ScopeCategory::Repository, Access::Read));
        assert!(scopes.allows(ScopeCategory::Repository, Access::Write));
        assert!(scopes.allows(ScopeCategory::User, Access::Read));
        assert!(!scopes.allows(ScopeCategory::User, Access::Write));
        assert!(!scopes.allows(ScopeCategory::Admin, Access::Read));

        let all = Scopes::parse("all").unwrap();
        for category in ScopeCategory::ALL {
            assert!(all.allows(category, Access::Write));
        }
        assert!(Scopes::NONE.is_empty());
        assert!(!Scopes::NONE.allows(ScopeCategory::Misc, Access::Read));
    }

    #[test]
    fn text_form_is_normalized() {
        let scopes = Scopes::parse("read:repository,write:issue,,write:repository,read:issue").unwrap();
        assert_eq!(scopes.to_string(), "write:issue,write:repository");
        assert_eq!(Scopes::parse("").unwrap(), Scopes::NONE);
        assert_eq!(Scopes::NONE.to_string(), "");

        let every_write: Vec<String> = ScopeCategory::ALL
            .into_iter()
            .map(|c| format!("write:{}", c.as_str()))
            .collect();
        assert_eq!(Scopes::parse(&every_write.join(",")).unwrap(), Scopes::ALL);
        assert_eq!(Scopes::ALL.to_string(), "all");
        assert_eq!(Scopes::parse("all,read:user").unwrap().to_string(), "all");

        let json = serde_json::to_string(&scopes).unwrap();
        assert_eq!(json, "\"write:issue,write:repository\"");
        assert_eq!(serde_json::from_str::<Scopes>(&json).unwrap(), scopes);
    }

    #[test]
    fn unknown_scopes_are_refused() {
        for bad in [
            "read",
            "read:",
            "admin:read",
            "write:repositories",
            "sudo",
            "READ:user",
        ] {
            assert_eq!(
                Scopes::parse(bad).unwrap_err(),
                ScopeError {
                    scope: bad.to_owned()
                },
                "{bad}"
            );
        }
    }

    #[test]
    fn tokens_are_limited_by_scopes_read_only_and_repositories() {
        let token = TokenActor::new(
            UserId::new(1),
            false,
            TokenId::new(2),
            Scopes::parse("write:repository").unwrap(),
            Some(Arc::from([RepoId::new(5)])),
            false,
        );
        assert!(token.permits(ScopeCategory::Repository, Access::Write));
        assert!(!token.permits(ScopeCategory::User, Access::Read));
        assert!(token.admits_repository(RepoId::new(5)));
        assert!(!token.admits_repository(RepoId::new(6)));

        let read_only = TokenActor {
            read_only: true,
            repositories: None,
            ..token
        };
        assert!(read_only.permits(ScopeCategory::Repository, Access::Read));
        assert!(!read_only.permits(ScopeCategory::Repository, Access::Write));
        assert!(read_only.admits_repository(RepoId::new(6)));

        let actor = Actor::Token(read_only);
        assert_eq!(
            actor.reference(),
            ActorRef::Token {
                user: UserId::new(1),
                token: TokenId::new(2)
            }
        );
        assert_eq!(actor.user_id(), Some(UserId::new(1)));
        assert_eq!(Actor::System.user_id(), None);
    }

    fn token_actor(scopes: &str, repos: Option<&[i64]>, read_only: bool) -> Actor {
        Actor::Token(TokenActor::new(
            UserId::new(1),
            false,
            TokenId::new(2),
            Scopes::parse(scopes).unwrap(),
            repos.map(|ids| ids.iter().map(|id| RepoId::new(*id)).collect()),
            read_only,
        ))
    }

    #[test]
    fn require_scope_enforces_scopes_and_read_only() {
        let write = Scope::Category(Access::Write, ScopeCategory::Repository);
        let read = Scope::Category(Access::Read, ScopeCategory::Repository);

        let token = token_actor("write:repository", None, false);
        assert_eq!(token.require_scope(write), Ok(()));
        assert_eq!(token.require_scope(read), Ok(()));
        assert_eq!(token.require_scope(Scope::All), Err(Error::Forbidden));
        let other = Scope::Category(Access::Read, ScopeCategory::Issue);
        assert_eq!(token.require_scope(other), Err(Error::Forbidden));

        let reader = token_actor("read:repository", None, false);
        assert_eq!(reader.require_scope(read), Ok(()));
        assert_eq!(reader.require_scope(write), Err(Error::Forbidden));

        // The read-only flag beats the scope.
        let read_only = token_actor("all", None, true);
        assert_eq!(read_only.require_scope(read), Ok(()));
        assert_eq!(read_only.require_scope(write), Err(Error::Forbidden));
        assert_eq!(read_only.require_scope(Scope::All), Err(Error::Forbidden));

        let all = token_actor("all", None, false);
        assert_eq!(all.require_scope(Scope::All), Ok(()));
        assert_eq!(all.require_scope(write), Ok(()));

        assert_eq!(Actor::System.require_scope(write), Ok(()));
        assert_eq!(
            Actor::User(UserActor::new(UserId::new(1), false)).require_scope(Scope::All),
            Ok(())
        );
        assert_eq!(Actor::Anonymous.require_scope(read), Err(Error::Unauthenticated));
    }

    #[test]
    fn repository_restriction_and_read_only_flag_are_visible_on_the_actor() {
        let restricted = token_actor("all", Some(&[5, 6]), false);
        assert!(restricted.may_access_repository(RepoId::new(5)));
        assert!(!restricted.may_access_repository(RepoId::new(7)));
        assert!(token_actor("all", None, false).may_access_repository(RepoId::new(7)));
        assert!(Actor::System.may_access_repository(RepoId::new(7)));
        assert!(Actor::Anonymous.may_access_repository(RepoId::new(7)));

        assert!(token_actor("all", None, true).is_read_only());
        assert!(!restricted.is_read_only());
        assert!(!Actor::System.is_read_only());
    }

    #[test]
    fn contains_compares_scope_sets() {
        let wide = Scopes::parse("write:issue,read:repository").unwrap();
        assert!(wide.contains(Scopes::parse("read:issue").unwrap()));
        assert!(wide.contains(Scopes::parse("write:issue,read:repository").unwrap()));
        assert!(!wide.contains(Scopes::parse("write:repository").unwrap()));
        assert!(!wide.contains(Scopes::ALL));
        assert!(Scopes::ALL.contains(wide));
        assert!(wide.contains(Scopes::NONE));
    }
}
