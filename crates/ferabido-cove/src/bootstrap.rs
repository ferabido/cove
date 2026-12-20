//! The first administrator at start (E04.3).
//!
//! A fresh instance has no user. At start (`Instance::start`) this module either
//!
//! - creates the administrator from the settings `bootstrap.*` (for containers) through the bootstrap
//!   service, which also creates the access token `bootstrap` (scope `all`); the token is written to
//!   `bootstrap.token_file` with mode 0600, never to the log;
//! - or logs that the settings are ignored, when an administrator exists;
//! - or logs what to run ([`admin_hint`]), when there is no administrator and no bootstrap setting.
//!
//! The rules (an administrator only once, the token) are the service's; this module only reads the
//! settings and files and writes the token file.

use std::fs::{File, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use cove_core::users::{self, CreateUser, Password};
use cove_core::{Actor, Ctx, Error, codes};

use crate::admin::describe;
use crate::admin::ops::{AdminOp, ErrorBody};
use crate::config::{BootstrapSettings, Settings};

/// What to run to create the first administrator of the instance with `settings`.
pub fn admin_hint(settings: &Settings) -> String {
    let mut hint = String::from("ferabido-cove");
    if settings.data_dir != Settings::default().data_dir {
        hint.push_str(&format!(" --data-dir {}", settings.data_dir.display()));
    }
    hint.push_str(" admin user create --admin --email <address> <name>");
    hint
}

/// Runs the bootstrap of the settings, or logs why not. Errors are English messages for the start error.
pub(crate) async fn at_start(settings: &Settings, ctx: &Ctx) -> Result<(), String> {
    let bootstrap = &settings.bootstrap;
    let exists = users::admin_exists(ctx, &Actor::System)
        .await
        .map_err(|e| format!("cannot look for an administrator: {e}"))?;
    let Some(name) = &bootstrap.admin_name else {
        if bootstrap != &BootstrapSettings::default() {
            tracing::warn!("bootstrap settings without bootstrap.admin_name are ignored");
        }
        if !exists {
            tracing::info!("no administrator yet - create one:  {}", admin_hint(settings));
        }
        return Ok(());
    };
    if exists {
        tracing::info!("an administrator exists; the bootstrap settings are ignored");
        return Ok(());
    }
    let Some(token_path) = &bootstrap.token_file else {
        return Err(
            "bootstrap.admin_name is set but bootstrap.token_file is not: the administrator's first \
             access token is written there"
                .to_owned(),
        );
    };
    let password = match &bootstrap.admin_password_file {
        Some(path) => Some(read_password(path)?),
        None => None,
    };
    // Opened before the administrator is created, so a token file that cannot be written stops the start
    // before anything happens. Not truncated yet: an existing file keeps its content until the new token
    // is there.
    let new_file = !token_path.exists();
    let mut token_file = open_token_file(token_path)?;
    // A token file this start created is removed again when the bootstrap fails.
    let discard = |file: File| {
        drop(file);
        if new_file {
            let _ = std::fs::remove_file(token_path);
        }
    };

    let input = CreateUser {
        name: name.clone(),
        email: bootstrap.admin_email.clone().unwrap_or_default(),
        password,
        ..CreateUser::default()
    };
    let created = match users::bootstrap_admin(ctx, &Actor::System, input).await {
        Ok(created) => created,
        Err(Error::Conflict { code }) if code == codes::ADMIN_EXISTS => {
            discard(token_file);
            tracing::info!("an administrator exists; the bootstrap settings are ignored");
            return Ok(());
        }
        Err(error) => {
            discard(token_file);
            let op = AdminOp::UserCreate {
                name: name.clone(),
                email: bootstrap.admin_email.clone().unwrap_or_default(),
                display_name: None,
                admin: true,
                password: None,
            };
            return Err(describe(&op, &ErrorBody::from(error)).join("; "));
        }
    };
    let Some(token) = created.token else {
        return Err("the bootstrap returned no access token".to_owned());
    };
    write_token(&mut token_file, token.secret.expose()).map_err(|e| {
        format!(
            "the administrator {name} was created, but its access token cannot be written to {}: {e}; \
             create another with `ferabido-cove admin token create`",
            token_path.display()
        )
    })?;
    tracing::info!(
        user = %name,
        token_file = %token_path.display(),
        "administrator created from the bootstrap settings; its access token is in the token file"
    );
    Ok(())
}

/// The password from its file: one line, one trailing newline removed.
fn read_password(path: &Path) -> Result<Password, String> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        format!(
            "cannot read bootstrap.admin_password_file {}: {e}",
            path.display()
        )
    })?;
    let one = text
        .strip_suffix('\n')
        .map_or(text.as_str(), |t| t.strip_suffix('\r').unwrap_or(t));
    if one.contains('\n') {
        return Err(format!(
            "bootstrap.admin_password_file {} has more than one line",
            path.display()
        ));
    }
    Ok(Password::new(one))
}

/// Opens (or creates) the token file with mode 0600, without truncating it.
fn open_token_file(path: &PathBuf) -> Result<File, String> {
    let cannot = |e: std::io::Error| format!("cannot open bootstrap.token_file {}: {e}", path.display());
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(cannot)?;
    // An existing file keeps its mode on open: make it private before the token goes in.
    file.set_permissions(Permissions::from_mode(0o600))
        .map_err(cannot)?;
    Ok(file)
}

fn write_token(file: &mut File, token: &str) -> std::io::Result<()> {
    file.set_len(0)?;
    file.write_all(format!("{token}\n").as_bytes())?;
    file.sync_all()
}
