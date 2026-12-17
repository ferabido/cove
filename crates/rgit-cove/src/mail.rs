//! The wiring of outgoing e-mail (E13.3): the policy the services see, the mailer made from `mail.*`, and the
//! handler of the job `mail.send`. Developer documentation: `docs/dev/mail.md`.

use std::sync::Arc;
use std::time::Duration;

use cove_core::Ctx;
use cove_core::mail::{self, Language, MailPolicy, Outgoing};
use cove_jobs::{Job, JobError};
use cove_mail::{Mailer, MailerConfig, Message, Secret, Security, SendError, SmtpSettings, Transport};

use crate::config::{MailSecurity, MailSettings, MailTransport, Settings};

/// What the services need to know of `mail.*`.
pub fn policy(settings: &Settings) -> MailPolicy {
    let mail = &settings.mail;
    let default_language = Language::parse(&mail.default_language).unwrap_or_else(|| {
        tracing::warn!(
            language = %mail.default_language,
            "mail.default_language is neither `en` nor `de`; using `en`"
        );
        Language::EN
    });
    MailPolicy {
        enabled: mail.enabled,
        default_language,
        max_attempts: mail.max_attempts.max(1),
        reply_address: Some(mail.incoming_address.trim().to_owned())
            .filter(|a| !a.is_empty() && mail.incoming_maildir.is_some()),
        incoming_maildir: mail
            .incoming_maildir
            .clone()
            .filter(|p| !p.as_os_str().is_empty()),
    }
}

/// The password: the file wins over the setting. Never logged.
fn password(mail: &MailSettings) -> Result<Option<Secret>, String> {
    if let Some(path) = &mail.password_file {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read mail.password_file {}: {e}", path.display()))?;
        let mut lines = text.lines();
        let line = lines.next().unwrap_or("").trim_end_matches('\r');
        if line.is_empty() || lines.any(|rest| !rest.trim().is_empty()) {
            return Err(format!(
                "mail.password_file {} must hold the password on one line",
                path.display()
            ));
        }
        return Ok(Some(Secret::new(line)));
    }
    Ok(mail.password.clone().filter(|p| !p.is_empty()).map(Secret::new))
}

/// The mailer of the settings, or why it cannot be made.
pub fn mailer(settings: &Settings) -> Result<Mailer, String> {
    let mail = &settings.mail;
    let transport = match mail.transport {
        MailTransport::Log => Transport::Log {
            dir: mail.log_dir.clone(),
        },
        MailTransport::Smtp => {
            let mut smtp = SmtpSettings::new(mail.host.trim());
            smtp.port = mail.port;
            smtp.security = match mail.security {
                MailSecurity::StartTls => Security::StartTls,
                MailSecurity::Tls => Security::Tls,
                MailSecurity::None => Security::None,
            };
            smtp.timeout = Duration::from_secs(mail.timeout_secs.max(1));
            smtp.accept_invalid_certs = mail.accept_invalid_certs;
            smtp.helo_name = Some(mail.helo_name.trim().to_owned()).filter(|n| !n.is_empty());
            if let Some(user) = mail.user.as_deref().filter(|u| !u.is_empty()) {
                let password = password(mail)?.ok_or("mail.user is set but no password is configured")?;
                smtp.credentials = Some((user.to_owned(), password));
            }
            Transport::Smtp(smtp)
        }
    };
    Mailer::new(&MailerConfig {
        from: mail.from.clone(),
        transport,
    })
    .map_err(|e| e.to_string())
}

/// The handler of `mail.send`: renders the message of the payload and delivers it. A payload that does not
/// parse and an address that cannot be used are permanent errors; an unreachable server, a TLS problem or a
/// 4xx answer retries with the backoff of the queue; a 5xx answer (refused login or recipient) is permanent.
pub fn handler(settings: &Settings) -> impl Fn(Ctx, Job) -> HandlerFuture + Send + Sync + 'static {
    let mailer: Arc<Result<Mailer, String>> = Arc::new(if settings.mail.enabled {
        mailer(settings).inspect_err(|reason| {
            tracing::error!(%reason, "mail is enabled but the mailer cannot be made; mail jobs will fail");
        })
    } else {
        Err("mail is disabled (mail.enabled)".to_owned())
    });
    move |ctx: Ctx, job: Job| {
        let mailer = Arc::clone(&mailer);
        Box::pin(async move {
            let outgoing: Outgoing = job.payload().map_err(JobError::permanent)?;
            let mailer = match mailer.as_ref() {
                Ok(mailer) => mailer,
                Err(reason) => return Err(JobError::permanent(reason)),
            };
            let prepared = mail::prepare(&ctx, &outgoing);
            let mut message = Message::new(prepared.to, prepared.subject, prepared.text);
            message.html = Some(prepared.html);
            message.message_id = prepared.message_id;
            message.in_reply_to = prepared.in_reply_to;
            message.references = prepared.references;
            message.list_unsubscribe = prepared.list_unsubscribe;
            message.list_unsubscribe_one_click = prepared.one_click;
            message.auto_submitted = prepared.auto_submitted;
            message.reply_to = prepared.reply_to;
            match mailer.send(&message).await {
                Ok(()) => Ok(()),
                Err(SendError::Temporary(reason)) => Err(JobError::retryable(reason)),
                Err(SendError::Permanent(reason)) => Err(JobError::permanent(reason)),
            }
        }) as HandlerFuture
    }
}

/// The future a handler returns.
pub type HandlerFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), JobError>> + Send>>;
