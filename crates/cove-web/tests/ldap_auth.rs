//! E04.13 through a real server and an in-process LDAP directory: sign-in in both modes, wrong passwords, people
//! outside the filter, the admin and restricted filters, group and SSH key synchronisation, the synchronisation
//! job, StartTLS and LDAPS, the connection test, and Git over HTTP with the directory password.

use std::time::Duration;

use cove_core::auth_sources::{
    self, CreateAuthSource, GroupMapping, LdapConfig, LdapMode, LdapSecurity, SourceConfig, UpdateAuthSource,
};
use cove_core::git_auth::{self, GitCredentials};
use cove_core::jobs::NewJob;
use cove_core::orgs::{self, CreateOrganization};
use cove_core::ssh_keys::{self, SshKeyQuery};
use cove_core::teams::{self, CreateTeam, Role, TeamMemberInput, TeamRef};
use cove_core::users::{
    self, CreateUser, Password, RegistrationPolicy, UpdateRegistrationSettings, UserRef, UserState,
};
use cove_core::{Actor, PageRequest};
use cove_test::ldap_server::{LdapOptions, TestLdapServer, TlsMode};
use cove_test::{TestClient, TestServer};
use serde_json::{Map, json};

const PASSWORD: &str = "a long setup passphrase";
const BASE: &str = "dc=example,dc=org";
const PEOPLE: &str = "ou=people,dc=example,dc=org";
const SERVICE_DN: &str = "cn=service,dc=example,dc=org";
const ED25519: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKu1k9GrmGOYxe1+IrSbhxxdx29GjOQ9Z9Ep5VxXEUBW k_ed25519_256@test";
const P256: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBMCkGOixubZSFJiTPkOwE/O4Ls7v9FJU/OjgjNLWgz7Nm7nSffRKTubO254mJvqlROzH3BsJwS1ecZpwexHQU94= k_ecdsa_256@test";

fn dn(uid: &str) -> String {
    format!("uid={uid},{PEOPLE}")
}

struct World {
    server: TestServer,
    ldap: TestLdapServer,
    source: i64,
}

fn person(ldap: &TestLdapServer, uid: &str, name: &str, class: &str, password: &str) {
    ldap.add(
        &dn(uid),
        &[
            ("objectClass", &[class]),
            ("uid", &[uid]),
            ("cn", &[name]),
            ("mail", &[&format!("{uid}@example.org")]),
            ("entryUUID", &[&format!("uuid-{uid}")]),
        ],
        Some(password),
    );
}

fn populate(ldap: &TestLdapServer) {
    ldap.add(
        SERVICE_DN,
        &[("objectClass", &["organizationalRole"]), ("cn", &["service"])],
        Some("svc-secret"),
    );
    person(ldap, "ann", "Ann Example", "inetOrgPerson", "ann-secret");
    person(ldap, "bob", "Bob Example", "inetOrgPerson", "bob-secret");
    // Not an inetOrgPerson: outside the user filter.
    person(
        ldap,
        "carl",
        "Carl Example",
        "organizationalPerson",
        "carl-secret",
    );
    ldap.add(
        &format!("cn=devs,ou=groups,{BASE}"),
        &[
            ("objectClass", &["groupOfNames"]),
            ("cn", &["devs"]),
            ("member", &[&dn("ann")]),
        ],
        None,
    );
    ldap.add(
        &format!("cn=ops,ou=groups,{BASE}"),
        &[
            ("objectClass", &["groupOfNames"]),
            ("cn", &["ops"]),
            ("member", &[&dn("bob")]),
        ],
        None,
    );
}

fn config(ldap: &TestLdapServer) -> LdapConfig {
    let mut config = LdapConfig::new("127.0.0.1", PEOPLE);
    config.port = ldap.port();
    config.security = LdapSecurity::None;
    config.bind_dn = Some(SERVICE_DN.into());
    config.bind_password = Some("svc-secret".into());
    config.timeout_secs = 5;
    config
}

async fn world_with(options: LdapOptions, change: impl FnOnce(&mut LdapConfig, &TestLdapServer)) -> World {
    let server = TestServer::start().await;
    let ctx = server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let ldap = TestLdapServer::start(options).await;
    populate(&ldap);
    let mut config = config(&ldap);
    change(&mut config, &ldap);
    let source = auth_sources::create_auth_source(
        ctx,
        &Actor::System,
        CreateAuthSource {
            name: "Directory".into(),
            config: SourceConfig::Ldap(config),
            enabled: true,
        },
    )
    .await
    .unwrap();
    World {
        server,
        ldap,
        source: source.id,
    }
}

async fn world() -> World {
    world_with(LdapOptions::default(), |_, _| {}).await
}

impl World {
    fn ctx(&self) -> &cove_core::Ctx {
        self.server.services()
    }

    /// Signs in through the password form; whether it worked.
    async fn sign_in(&self, login: &str, password: &str) -> bool {
        let client = self.server.client();
        let token = client.csrf_token("/user/login").await;
        let response = client
            .post_form_csrf("/user/login", &token, &[("login", login), ("password", password)])
            .await;
        response.status() == 303 && signed_in(&client).await
    }

    async fn user(&self, name: &str) -> Option<cove_core::users::User> {
        users::get_user(self.ctx(), &Actor::System, UserRef::Name(name.into()))
            .await
            .ok()
    }

    async fn is_admin(&self, name: &str) -> bool {
        self.user(name).await.unwrap().private.unwrap().is_admin
    }

    async fn state(&self, name: &str) -> UserState {
        self.user(name).await.unwrap().private.unwrap().state
    }

    async fn sync(&self) -> cove_core::auth_sources::TestOutcome {
        auth_sources::sync_auth_source(self.ctx(), &Actor::System, self.source)
            .await
            .unwrap()
    }

    async fn settings(&self, patch: serde_json::Value) {
        let serde_json::Value::Object(settings) = patch else {
            panic!("an object")
        };
        auth_sources::update_auth_source(
            self.ctx(),
            &Actor::System,
            UpdateAuthSource {
                id: self.source,
                name: None,
                enabled: None,
                settings: Some(settings),
            },
        )
        .await
        .unwrap();
    }

    async fn keys_of(&self, name: &str) -> Vec<String> {
        ssh_keys::list_keys(
            self.ctx(),
            &Actor::System,
            SshKeyQuery {
                user: Some(UserRef::Name(name.into())),
            },
            PageRequest::first().with_limit(100),
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|k| k.public_key)
        .collect()
    }

    async fn team_members(&self, org: &str, team: &str) -> Vec<String> {
        teams::list_team_members(
            self.ctx(),
            &Actor::System,
            TeamRef::Name {
                org: org.to_owned().into(),
                name: team.into(),
            },
            PageRequest::first(),
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| m.name)
        .collect()
    }
}

async fn signed_in(client: &TestClient) -> bool {
    client.get("/user/settings/linked").await.status() == 200
}

#[tokio::test]
async fn bind_dn_mode_signs_in_and_registers_the_account() {
    let w = world().await;
    assert!(w.sign_in("ann", "ann-secret").await);
    let ann = w.user("ann").await.expect("the account was created");
    assert_eq!(ann.display_name, "Ann Example");
    assert_eq!(ann.private.as_ref().unwrap().email, "ann@example.org");
    assert!(!w.is_admin("ann").await);
    // The second sign-in finds the account and does not make another.
    assert!(w.sign_in("ann", "ann-secret").await);
    assert!(w.user("ann-2").await.is_none());
    let identities = auth_sources::list_identities(w.ctx(), &Actor::System, UserRef::Name("ann".into()))
        .await
        .unwrap();
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].login_name, "ann");
    // The linked identity is the directory's unique id, not the login.
    let list = auth_sources::list_auth_sources(w.ctx(), &Actor::System)
        .await
        .unwrap();
    assert_eq!(list[0].linked_accounts, 1);
}

#[tokio::test]
async fn wrong_passwords_unknown_people_and_the_filter_refuse() {
    let w = world().await;
    assert!(!w.sign_in("ann", "wrong").await);
    assert!(!w.sign_in("nobody", "ann-secret").await);
    // Carl has the right password but is outside the user filter.
    assert!(!w.sign_in("carl", "carl-secret").await);
    // The service account is no person.
    assert!(!w.sign_in("service", "svc-secret").await);
    // A login cannot rewrite the filter.
    assert!(!w.sign_in("*", "ann-secret").await);
    assert!(!w.sign_in("*)(uid=*", "ann-secret").await);
    assert!(!w.sign_in("ann)(|(uid=*", "x").await);
    assert!(w.user("ann").await.is_none());
    assert!(w.user("carl").await.is_none());
    // An empty password is never sent to the directory (it would be an anonymous bind, which succeeds).
    assert!(!w.sign_in("ann", "").await);
    for bind in w.ldap.binds() {
        assert!(
            !(bind.empty_password && bind.dn == dn("ann")),
            "no bind with an empty password for a person: {bind:?}"
        );
    }
}

#[tokio::test]
async fn simple_mode_binds_with_the_dn_template() {
    let w = world_with(LdapOptions::default(), |config, _| {
        config.mode = LdapMode::Simple;
        config.bind_dn = None;
        config.bind_password = None;
        config.user_dn_template = Some(format!("uid=%s,{PEOPLE}"));
        config.user_filter = Some("(objectClass=inetOrgPerson)".into());
    })
    .await;
    assert!(w.sign_in("bob", "bob-secret").await);
    assert!(w.user("bob").await.is_some());
    assert!(!w.sign_in("bob", "nope").await);
    // Carl binds fine but the filter keeps him out.
    assert!(!w.sign_in("carl", "carl-secret").await);
    assert!(w.user("carl").await.is_none());
    // A login with DN syntax cannot leave the template's place.
    assert!(!w.sign_in("bob,ou=other", "bob-secret").await);
    assert!(
        w.ldap
            .binds()
            .iter()
            .all(|b| b.dn.starts_with("uid=") && b.dn.ends_with(PEOPLE) || !b.ok),
        "only DNs from the template"
    );
}

#[tokio::test]
async fn the_admin_and_restricted_filters_decide_the_flag_and_entry() {
    let w = world_with(LdapOptions::default(), |config, ldap| {
        config.admin_filter = Some("(uid=bob)".into());
        config.restricted_filter = Some("(description=locked)".into());
        ldap.set_attribute(&dn("carl"), "objectClass", &["inetOrgPerson"]);
        ldap.set_attribute(&dn("carl"), "description", &["locked"]);
    })
    .await;
    assert!(w.sign_in("bob", "bob-secret").await);
    assert!(w.is_admin("bob").await);
    assert!(w.sign_in("ann", "ann-secret").await);
    assert!(!w.is_admin("ann").await);
    assert!(
        !w.sign_in("carl", "carl-secret").await,
        "restricted people stay out"
    );
    // The flag follows the directory at the next sign-in (root is the other administrator, so bob may lose it).
    w.settings(json!({"admin_filter": "(uid=nobody)"})).await;
    assert!(w.sign_in("bob", "bob-secret").await);
    assert!(!w.is_admin("bob").await);
}

#[tokio::test]
async fn groups_map_to_mapped_teams_only() {
    let w = world_with(LdapOptions::default(), |config, _| {
        config.group_base = Some(format!("ou=groups,{BASE}"));
        config.group_filter = Some("(objectClass=groupOfNames)".into());
        config.policy.group_mappings = vec![GroupMapping {
            group: "devs".into(),
            organization: "acme".into(),
            team: "developers".into(),
        }];
    })
    .await;
    let ctx = w.ctx();
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            owner: Some(UserRef::Name("root".into())),
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for team in ["developers", "other"] {
        teams::create_team(ctx, &Actor::System, CreateTeam::new("acme", team, Role::Write))
            .await
            .unwrap();
    }
    assert!(w.sign_in("ann", "ann-secret").await);
    assert!(w.sign_in("bob", "bob-secret").await);
    assert_eq!(w.team_members("acme", "developers").await, vec!["ann".to_owned()]);
    // A team that is not mapped is left alone, also for people the directory knows.
    teams::add_team_member(
        ctx,
        &Actor::System,
        TeamMemberInput {
            team: TeamRef::Name {
                org: "acme".to_owned().into(),
                name: "other".into(),
            },
            user: UserRef::Name("ann".into()),
        },
    )
    .await
    .unwrap();
    // Ann leaves the group at the directory: the next sign-in removes her from the mapped team only.
    w.ldap
        .set_attribute(&format!("cn=devs,ou=groups,{BASE}"), "member", &[&dn("bob")]);
    assert!(w.sign_in("ann", "ann-secret").await);
    assert!(
        !w.team_members("acme", "developers")
            .await
            .contains(&"ann".to_owned())
    );
    assert!(w.team_members("acme", "other").await.contains(&"ann".to_owned()));
}

#[tokio::test]
async fn the_synchronisation_maps_groups_updates_attributes_and_the_admin_flag() {
    let w = world_with(LdapOptions::default(), |config, _| {
        config.group_base = Some(format!("ou=groups,{BASE}"));
        config.policy.group_mappings = vec![GroupMapping {
            group: "cn=devs,ou=groups,dc=example,dc=org".into(),
            organization: "acme".into(),
            team: "developers".into(),
        }];
        config.policy.admin_group = Some("ops".into());
    })
    .await;
    orgs::create_organization(
        w.ctx(),
        &Actor::System,
        CreateOrganization {
            owner: Some(UserRef::Name("root".into())),
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    teams::create_team(
        w.ctx(),
        &Actor::System,
        CreateTeam::new("acme", "developers", Role::Write),
    )
    .await
    .unwrap();
    assert!(w.sign_in("ann", "ann-secret").await);
    assert!(w.sign_in("bob", "bob-secret").await);
    assert!(w.is_admin("bob").await);
    assert_eq!(w.team_members("acme", "developers").await, vec!["ann".to_owned()]);

    // The directory changes: bob joins devs and leaves ops, ann leaves devs and gets a new name and address.
    w.ldap
        .set_attribute(&format!("cn=devs,ou=groups,{BASE}"), "member", &[&dn("bob")]);
    w.ldap
        .set_attribute(&format!("cn=ops,ou=groups,{BASE}"), "member", &[]);
    w.ldap.set_attribute(&dn("ann"), "cn", &["Ann Renamed"]);
    w.ldap.set_attribute(&dn("ann"), "mail", &["ann.new@example.org"]);
    let outcome = w.sync().await;
    assert!(outcome.ok, "{}", outcome.message);
    assert_eq!(w.team_members("acme", "developers").await, vec!["bob".to_owned()]);
    assert!(
        !w.is_admin("bob").await,
        "root stays an administrator, so bob may lose the flag"
    );
    let ann = w.user("ann").await.unwrap();
    assert_eq!(ann.display_name, "Ann Renamed");
    assert_eq!(ann.private.unwrap().email, "ann.new@example.org");
    let list = auth_sources::list_auth_sources(w.ctx(), &Actor::System)
        .await
        .unwrap();
    assert!(list[0].last_sync.as_ref().is_some_and(|s| s.ok));
}

#[tokio::test]
async fn ssh_keys_follow_the_attribute_and_only_those_from_the_directory() {
    let w = world_with(LdapOptions::default(), |config, ldap| {
        config.attr_ssh_keys = Some("sshPublicKey".into());
        ldap.set_attribute(&dn("ann"), "sshPublicKey", &[ED25519]);
    })
    .await;
    assert!(w.sign_in("ann", "ann-secret").await);
    let canonical = |line: &str| line.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    assert_eq!(w.keys_of("ann").await, vec![canonical(ED25519)]);

    // A key the person added themselves is never touched by the synchronisation.
    ssh_keys::add_key(
        w.ctx(),
        &Actor::System,
        ssh_keys::AddSshKey {
            user: Some(UserRef::Name("ann".into())),
            title: Some("laptop".into()),
            key: P256.into(),
        },
    )
    .await
    .unwrap();
    // The directory swaps its key for nothing: the key from the directory goes, the own key stays.
    w.ldap.set_attribute(&dn("ann"), "sshPublicKey", &[]);
    let outcome = w.sync().await;
    assert!(outcome.ok, "{}", outcome.message);
    assert_eq!(w.keys_of("ann").await, vec![canonical(P256)]);

    // And a new key at the directory arrives with the next synchronisation.
    w.ldap.set_attribute(&dn("ann"), "sshPublicKey", &[ED25519]);
    w.sync().await;
    let mut keys = w.keys_of("ann").await;
    keys.sort();
    let mut expected = vec![canonical(ED25519), canonical(P256)];
    expected.sort();
    assert_eq!(keys, expected);
}

#[tokio::test]
async fn the_synchronisation_disables_people_the_directory_lost_and_enables_them_again() {
    let w = world().await;
    assert!(w.sign_in("ann", "ann-secret").await);
    assert!(w.sign_in("bob", "bob-secret").await);
    w.ldap.remove(&dn("ann"));
    let outcome = w.sync().await;
    assert!(outcome.ok, "{}", outcome.message);
    assert_eq!(w.state("ann").await, UserState::Disabled);
    assert_eq!(w.state("bob").await, UserState::Active);

    // She returns: only an account the synchronisation disabled is enabled again.
    person(&w.ldap, "ann", "Ann Example", "inetOrgPerson", "ann-secret");
    w.sync().await;
    assert_eq!(w.state("ann").await, UserState::Active);
    // An administrator disables bob: the directory still has him, and he stays disabled.
    users::disable_user(w.ctx(), &Actor::System, UserRef::Name("bob".into()))
        .await
        .unwrap();
    w.sync().await;
    assert_eq!(w.state("bob").await, UserState::Disabled);

    // A directory that suddenly returns nobody is a failure of the directory, not the end of the company.
    w.ldap.clear();
    w.ldap
        .add(SERVICE_DN, &[("cn", &["service"])], Some("svc-secret"));
    let outcome = w.sync().await;
    assert!(!outcome.ok, "{}", outcome.message);
    assert_eq!(w.state("ann").await, UserState::Active);
}

#[tokio::test]
async fn the_switch_decides_whether_the_synchronisation_disables() {
    let w = world_with(LdapOptions::default(), |config, _| {
        config.sync_disable_missing = false
    })
    .await;
    assert!(w.sign_in("ann", "ann-secret").await);
    w.ldap.remove(&dn("ann"));
    assert!(w.sync().await.ok);
    assert_eq!(w.state("ann").await, UserState::Active);
}

#[tokio::test]
async fn the_job_runs_due_synchronisations() {
    let w = world_with(LdapOptions::default(), |config, _| {
        config.sync_enabled = true;
        config.sync_interval_secs = 3600;
    })
    .await;
    assert!(w.sign_in("ann", "ann-secret").await);
    w.ldap.remove(&dn("ann"));
    cove_core::jobs::enqueue(w.ctx(), &Actor::System, &NewJob::new(auth_sources::SYNC_JOB))
        .await
        .unwrap();
    let mut disabled = false;
    for _ in 0..100 {
        if w.state("ann").await == UserState::Disabled {
            disabled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(disabled, "the job synchronised the source");
    // Not due again within the interval: a second run does nothing.
    // (The job records the end of its run a moment after the state changed: wait for it.)
    let mut due = 1;
    for _ in 0..50 {
        due = auth_sources::run_due_syncs(w.ctx()).await;
        if due == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(due, 0);
    person(&w.ldap, "ann", "Ann Example", "inetOrgPerson", "ann-secret");
    assert_eq!(auth_sources::run_due_syncs(w.ctx()).await, 0);
    assert_eq!(w.state("ann").await, UserState::Disabled);
}

#[tokio::test]
async fn starttls_and_ldaps_work_with_a_trusted_authority() {
    for (tls, security) in [
        (TlsMode::StartTls, LdapSecurity::StartTls),
        (TlsMode::Ldaps, LdapSecurity::Ldaps),
    ] {
        let w = world_with(
            LdapOptions {
                tls,
                ..Default::default()
            },
            |config, ldap| {
                config.security = security;
                config.ca_certificate = Some(ldap.certificate().to_owned());
                // The certificate is for `localhost` and `127.0.0.1`.
                config.host = "localhost".into();
            },
        )
        .await;
        let probe = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
            .await
            .unwrap();
        assert!(probe.ok, "{security:?}: {}", probe.message);
        assert!(w.sign_in("ann", "ann-secret").await, "{security:?}");
        assert!(
            w.ldap.binds().iter().all(|b| b.tls),
            "every bind was encrypted ({security:?})"
        );
        assert!(!w.sign_in("ann", "wrong").await);
        let outcome = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
            .await
            .unwrap();
        assert!(outcome.ok, "{}", outcome.message);
    }
}

#[tokio::test]
async fn a_certificate_nobody_trusts_is_refused_unless_verification_is_off() {
    let w = world_with(
        LdapOptions {
            tls: TlsMode::Ldaps,
            ..Default::default()
        },
        |config, _| {
            config.security = LdapSecurity::Ldaps;
            config.host = "localhost".into();
        },
    )
    .await;
    assert!(
        !w.sign_in("ann", "ann-secret").await,
        "the certificate is self-signed"
    );
    let outcome = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(!outcome.ok);
    assert!(!outcome.message.contains("secret"));
    w.settings(json!({"skip_verify": true})).await;
    assert!(w.sign_in("ann", "ann-secret").await);
}

#[tokio::test]
async fn a_directory_that_refuses_plain_connections_is_not_used_without_starttls() {
    // The source is set to StartTLS but the server only speaks plain LDAP: nobody signs in.
    let w = world_with(LdapOptions::default(), |config, _| {
        config.security = LdapSecurity::StartTls
    })
    .await;
    assert!(!w.sign_in("ann", "ann-secret").await);
    assert!(
        w.ldap.binds().is_empty(),
        "no password was sent over the unencrypted connection"
    );
}

#[tokio::test]
async fn test_connection_binds_and_searches() {
    let w = world().await;
    let outcome = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(outcome.ok, "{}", outcome.message);
    let source = auth_sources::get_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(source.last_test.unwrap().ok);

    // A wrong service password.
    w.settings(json!({"bind_password": "wrong"})).await;
    let outcome = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(!outcome.ok);
    // Nothing found: wrong user base.
    w.settings(json!({"bind_password": "svc-secret", "user_base": "ou=nobody,dc=example,dc=org"}))
        .await;
    let outcome = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(!outcome.ok);
    // Nobody listens.
    w.settings(json!({"user_base": PEOPLE, "port": 1})).await;
    let outcome = auth_sources::test_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    assert!(!outcome.ok);
}

#[tokio::test]
async fn the_secret_is_sealed_and_never_shown() {
    let w = world().await;
    let source = auth_sources::get_auth_source(w.ctx(), &Actor::System, w.source)
        .await
        .unwrap();
    let text = source.config.to_string();
    assert!(!text.contains("svc-secret"));
    assert_eq!(source.config["bind_password_set"], json!(true));
}

#[tokio::test]
async fn registration_rules_apply_to_directory_people() {
    let w = world().await;
    users::update_registration_settings(
        w.ctx(),
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Closed),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    assert!(!w.sign_in("ann", "ann-secret").await);
    assert!(w.user("ann").await.is_none());
    // An account that exists already is not made again: its address is taken (no automatic linking).
    users::create_user(
        w.ctx(),
        &Actor::System,
        CreateUser {
            name: "annie".into(),
            email: "ann@example.org".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::update_registration_settings(
        w.ctx(),
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    assert!(!w.sign_in("ann", "ann-secret").await);
    assert!(w.user("ann").await.is_none());
}

#[tokio::test]
async fn git_over_http_accepts_the_directory_password() {
    let w = world().await;
    let basic = |login: &str, secret: &str| GitCredentials::Basic {
        login: login.to_owned(),
        secret: Password::new(secret),
    };
    let actor = git_auth::authenticate(w.ctx(), &basic("ann", "ann-secret"), None)
        .await
        .unwrap();
    assert!(actor.user_id().is_some());
    assert!(w.user("ann").await.is_some());
    assert!(
        git_auth::authenticate(w.ctx(), &basic("ann", "wrong"), None)
            .await
            .is_err()
    );
    assert!(
        git_auth::authenticate(w.ctx(), &basic("carl", "carl-secret"), None)
            .await
            .is_err()
    );
    // Local passwords keep working as before.
    assert!(
        git_auth::authenticate(w.ctx(), &basic("root", PASSWORD), None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn invalid_settings_are_refused() {
    let w = world().await;
    let ctx = w.ctx();
    let mut bad = LdapConfig::new("", "");
    bad.user_filter = Some("(uid=nothing)".into());
    bad.timeout_secs = 0;
    let error = auth_sources::create_auth_source(
        ctx,
        &Actor::System,
        CreateAuthSource {
            name: "Bad".into(),
            config: SourceConfig::Ldap(bad),
            enabled: true,
        },
    )
    .await
    .unwrap_err();
    let cove_core::Error::Invalid { fields } = error else {
        panic!("invalid")
    };
    let names: Vec<String> = fields.iter().map(|f| f.field.to_string()).collect();
    for expected in ["host", "user_base", "user_filter", "timeout_secs"] {
        assert!(names.iter().any(|n| n == expected), "{expected} in {names:?}");
    }
    let mut map = Map::new();
    map.insert("host".into(), json!("x"));
    assert!(SourceConfig::from_settings(cove_core::auth_sources::SourceKind::Ldap, map).is_ok());
}

#[tokio::test]
async fn the_admin_pages_add_change_and_synchronise_a_directory() {
    let w = world().await;
    let admin = w.server.client();
    let token = admin.csrf_token("/user/login?local=1").await;
    admin
        .post_form_csrf(
            "/user/login",
            &token,
            &[("login", "root"), ("password", PASSWORD)],
        )
        .await
        .assert_status(303);
    let page = admin.get("/-/admin/auth/new?kind=ldap").await;
    assert!(page.text().contains("name=\"user_filter\""));
    assert!(page.text().contains("name=\"kind\" value=\"ldap\""));
    let smtp = admin.get("/-/admin/auth/new?kind=smtp").await;
    assert!(smtp.text().contains("name=\"allowed_domains\""));

    let token = admin.csrf_token("/-/admin/auth/new?kind=ldap").await;
    let port = w.ldap.port().to_string();
    let created = admin
        .post_form_csrf(
            "/-/admin/auth",
            &token,
            &[
                ("kind", "ldap"),
                ("name", "Second directory"),
                ("host", "127.0.0.1"),
                ("port", port.as_str()),
                ("security", "none"),
                ("mode", "bind_dn"),
                ("bind_dn", SERVICE_DN),
                ("bind_password", "svc-secret"),
                ("user_base", PEOPLE),
                ("user_filter", "(&(objectClass=inetOrgPerson)(uid=%s))"),
                ("sync_enabled", "1"),
                ("sync_disable_missing", "1"),
                ("auto_register", "1"),
                ("enabled", "1"),
            ],
        )
        .await;
    created.assert_status(303);
    let edit_path = created.location().unwrap().to_owned();
    let edit = admin.get(&edit_path).await;
    assert!(!edit.text().contains("svc-secret"), "the password is never shown");
    assert!(
        edit.text().contains("sync-source"),
        "the synchronise button is there"
    );
    let id = edit_path
        .trim_start_matches("/-/admin/auth/")
        .split('?')
        .next()
        .unwrap()
        .to_owned();
    let token = admin.csrf_token(&edit_path).await;
    admin
        .post_form_csrf(&format!("/-/admin/auth/{id}/test"), &token, &[])
        .await
        .assert_status(303);
    admin
        .post_form_csrf(&format!("/-/admin/auth/{id}/sync"), &token, &[])
        .await
        .assert_status(303);
    let edit = admin.get(&format!("/-/admin/auth/{id}")).await;
    assert!(
        edit.text().contains("last-sync"),
        "the last synchronisation is shown"
    );
    assert!(admin.get("/-/admin/auth").await.text().contains("ldap 127.0.0.1"));
    // Saving without a password keeps the stored one.
    let token = admin.csrf_token(&format!("/-/admin/auth/{id}")).await;
    admin
        .post_form_csrf(
            &format!("/-/admin/auth/{id}"),
            &token,
            &[
                ("name", "Second directory"),
                ("host", "127.0.0.1"),
                ("port", port.as_str()),
                ("security", "none"),
                ("mode", "bind_dn"),
                ("bind_dn", SERVICE_DN),
                ("user_base", PEOPLE),
                ("user_filter", "(&(objectClass=inetOrgPerson)(uid=%s))"),
                ("enabled", "1"),
            ],
        )
        .await
        .assert_status(303);
    let tested = auth_sources::test_auth_source(w.ctx(), &Actor::System, id.parse().unwrap())
        .await
        .unwrap();
    assert!(tested.ok, "{}", tested.message);
}
