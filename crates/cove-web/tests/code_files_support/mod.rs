//! A server with repositories that have content, for the code page tests: pushed with the `git` client
//! over smart HTTP, as a user would.

#![allow(dead_code)]

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx, Scopes};
use cove_test::{GitClient, TestClient, TestServer};

pub const PASSWORD: &str = "a long setup passphrase";

/// One file of a commit: path and bytes.
pub type Files<'a> = &'a [(&'a str, &'a [u8])];

pub async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

/// The first administrator, so the instance is set up and pages are served.
pub async fn admin(ctx: &Ctx) {
    let input = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, input).await.unwrap();
}

pub async fn token(ctx: &Ctx, name: &str) -> String {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(name.into()),
            name: "test".into(),
            scopes: Scopes::parse("all").unwrap(),
            ..CreateToken::default()
        },
    )
    .await
    .unwrap();
    created.secret.expose().to_owned()
}

pub async fn create_repo(ctx: &Ctx, owner: &str, name: &str, visibility: Visibility) {
    let input = CreateRepository {
        owner: Some(UserRef::Name(owner.to_owned())),
        name: name.to_owned(),
        visibility,
        ..Default::default()
    };
    repos::create_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
}

pub async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
}

/// A local clone of `owner/name` the test commits in and pushes from.
pub struct Work<'a> {
    pub git: &'a GitClient,
    pub dir: std::path::PathBuf,
    pub url: String,
}

impl<'a> Work<'a> {
    pub fn new(git: &'a GitClient, server: &TestServer, token: &str, owner: &str, name: &str) -> Work<'a> {
        let work = git.env().work_dir();
        git.run(&work, ["init", "-q", "-b", "main", name]);
        let url = server.url(&format!("/{owner}/{name}.git")).replacen(
            "http://",
            &format!("http://x-access-token:{token}@"),
            1,
        );
        Work {
            git,
            dir: work.join(name),
            url,
        }
    }

    pub fn write(&self, path: &str, bytes: &[u8]) {
        let file = self.dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }

    pub fn commit(&self, message: &str, files: Files<'_>) -> String {
        for (path, bytes) in files {
            self.write(path, bytes);
        }
        self.git.run(&self.dir, ["add", "-A"]);
        self.git.run(&self.dir, ["commit", "-q", "-m", message]);
        self.git.run(&self.dir, ["rev-parse", "HEAD"]).trim().to_owned()
    }

    pub fn git(&self, args: &[&str]) -> String {
        self.git.run(&self.dir, args.iter().copied())
    }

    pub fn push(&self, refs: &[&str]) {
        let mut args = vec!["push", "-q", self.url.as_str()];
        args.extend_from_slice(refs);
        self.git.run(&self.dir, args);
    }
}
