//! Incoming repository transfers (E05.21): `/-/transfers` lists the transfers waiting for the viewer (or an
//! organization they own) and accepts or declines each; the dashboard links here when one is waiting.
//! The services (`repos::list_incoming_transfers`, `accept_transfer`, `decline_transfer`) decide.

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::repos::{self, RepoRef, RepositoryTransfer};
use cove_core::{Ctx, Error};

use super::form::{ListQuery, next_link, page_request};
use super::repo_header::{FormErrors, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/transfers", get(list))
        .route("/-/transfers/{owner}/{repo}/accept", post(accept))
        .route("/-/transfers/{owner}/{repo}/decline", post(decline))
}

struct Row {
    owner: String,
    name: String,
    description: String,
    recipient: String,
    doer: String,
    when: String,
}

fn row(transfer: &RepositoryTransfer) -> Row {
    Row {
        owner: transfer.owner.name.clone(),
        name: transfer.name.clone(),
        description: transfer.description.clone(),
        recipient: transfer.recipient.name.clone(),
        doer: transfer.doer.name.clone(),
        when: i18n::ago(transfer.created_at.as_unix_millis() / 1000),
    }
}

#[derive(Template)]
#[template(path = "pages/transfers/list.html")]
struct ListPage {
    shell: Shell,
    saved: bool,
    errors: FormErrors,
    rows: Vec<Row>,
    next_url: Option<String>,
}

async fn page(ctx: &Ctx, user: &SignedInUser, saved: bool, cursor: &str, errors: FormErrors) -> Response {
    let list = match repos::list_incoming_transfers(ctx, user.actor(), page_request(cursor)).await {
        Ok(list) => list,
        Err(error) => return super::repo_header::failure(&error, "/-/transfers"),
    };
    let refused = errors.any();
    unprocessable(
        render(&ListPage {
            shell: Shell::new(ctx, user.viewer(), "/-/transfers", "dashboard").await,
            saved,
            errors,
            rows: list.items.iter().map(row).collect(),
            next_url: next_link("/-/transfers", list.next_cursor),
        }),
        refused,
    )
}

async fn list(State(ctx): State<Ctx>, user: SignedInUser, Query(query): Query<ListQuery>) -> Response {
    page(
        &ctx,
        &user,
        !query.saved.is_empty(),
        &query.cursor,
        FormErrors::default(),
    )
    .await
}

async fn answer(ctx: &Ctx, user: &SignedInUser, result: Result<(), Error>) -> Response {
    match result {
        Ok(()) => Redirect::to("/-/transfers?saved=1").into_response(),
        Err(error @ (Error::Forbidden | Error::Unauthenticated)) => {
            super::repo_header::failure(&error, "/-/transfers")
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            page(ctx, user, false, "", errors).await
        }
    }
}

async fn accept(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    let result = repos::accept_transfer(&ctx, user.actor(), RepoRef::name(owner, name))
        .await
        .map(|_| ());
    answer(&ctx, &user, result).await
}

async fn decline(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
) -> Response {
    let result = repos::decline_transfer(&ctx, user.actor(), RepoRef::name(owner, name)).await;
    answer(&ctx, &user, result).await
}
