//! The wiring of the background jobs (E01.11): the handlers an instance registers, the periodic tasks it
//! schedules, and the start of the worker pool. How to write a handler and queue a job: `docs/dev/jobs.md`.
//!
//! New handlers go into [`registry`]; new periodic tasks into [`schedules`].

use std::sync::Arc;
use std::time::Duration;

use cove_core::Ctx;
use cove_jobs::{Job, JobError, NewJob, NowFn, Options, Registry, Runner, Schedule};

use crate::config::Settings;
use crate::maintenance;

/// The handlers of the server, by job name. Each gets the service context and the job.
pub fn registry(settings: &Settings) -> Registry<Ctx> {
    let mut registry = Registry::new();
    registry.register(cove_core::mail::JOB, crate::mail::handler(settings));
    registry.register(maintenance::JOB_NAME, |ctx: Ctx, _job: Job| async move {
        let report = maintenance::run_once(&ctx).await;
        // A failing purge is logged by `run_once`; the next run tries again, so the job itself succeeds.
        let _ = report;
        Ok::<(), JobError>(())
    });
    registry.register(cove_core::maintenance::JOB, |ctx: Ctx, _job: Job| async move {
        // One repository after the other; a failing one is logged and counted by the service.
        match cove_core::maintenance::run_all(
            &ctx,
            &cove_core::Actor::System,
            cove_core::maintenance::Task::Gc,
        )
        .await
        {
            Ok(summary) => {
                tracing::info!(?summary, "repository maintenance finished");
                Ok(())
            }
            Err(error) => Err(JobError::retryable(error.to_string())),
        }
    });
    registry.register(
        cove_core::maintenance::AUTO_PACK_JOB,
        |ctx: Ctx, job: Job| async move {
            // The loose objects a small push left, packed once there are many.
            cove_core::maintenance::run_auto_pack_job(&ctx, &job.payload)
                .await
                .map_err(|error| JobError::retryable(error.to_string()))
        },
    );
    registry.register(
        cove_core::attachments::CLEANUP_JOB,
        |ctx: Ctx, _job: Job| async move {
            // Stale unattached uploads, unreferenced objects, abandoned staging files.
            match cove_core::attachments::cleanup_attachments(&ctx, &cove_core::Actor::System).await {
                Ok(report) => {
                    tracing::info!(?report, "attachment cleanup finished");
                    Ok(())
                }
                Err(error) => Err(JobError::retryable(error.to_string())),
            }
        },
    );
    registry.register(
        cove_core::packages::CLEANUP_JOB,
        |ctx: Ctx, _job: Job| async move {
            // Cleanup rules, unfinished container uploads, unreferenced blobs, expired registry tokens.
            match cove_core::packages::cleanup_packages(&ctx, &cove_core::Actor::System).await {
                Ok(report) => {
                    tracing::info!(?report, "package cleanup finished");
                    Ok(())
                }
                Err(error) => Err(JobError::retryable(error.to_string())),
            }
        },
    );
    registry.register(
        cove_core::actions::runs::REAP_JOB,
        |ctx: Ctx, _job: Job| async move {
            // Tasks whose runner went silent, endless tasks, jobs nobody takes.
            match cove_core::actions::runs::reap(&ctx).await {
                Ok(ended) => {
                    tracing::debug!(?ended, "actions reaper finished");
                    Ok(())
                }
                Err(error) => Err(JobError::retryable(error.to_string())),
            }
        },
    );
    registry.register(
        cove_core::actions::events::SCHEDULE_JOB,
        |ctx: Ctx, _job: Job| async move {
            // The `schedule` triggers that are due.
            match cove_core::actions::events::run_due_schedules(&ctx).await {
                Ok(started) => {
                    tracing::debug!(started, "actions schedules finished");
                    Ok(())
                }
                Err(error) => Err(JobError::retryable(error.to_string())),
            }
        },
    );
    registry.register(
        cove_core::actions::cleanup::CLEANUP_JOB,
        |ctx: Ctx, _job: Job| async move {
            // Expired artifacts, unfinished uploads and unused cache entries.
            match cove_core::actions::cleanup::run(&ctx).await {
                Ok(removed) => {
                    tracing::debug!(?removed, "actions cleanup finished");
                    Ok(())
                }
                Err(error) => Err(JobError::retryable(error.to_string())),
            }
        },
    );
    registry.register(
        cove_core::auth_sources::SYNC_JOB,
        |ctx: Ctx, _job: Job| async move {
            // Each source has its own interval; the job only looks which ones are due. Failures are recorded
            // with the source and logged, so the job itself succeeds.
            let _ = cove_core::auth_sources::run_due_syncs(&ctx).await;
            Ok::<(), JobError>(())
        },
    );
    registry.register(cove_core::hooks::DISPATCH_JOB, |ctx: Ctx, job: Job| async move {
        cove_core::hooks::run_dispatch_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::hooks::DELIVER_JOB, |ctx: Ctx, job: Job| async move {
        cove_core::hooks::run_deliver_job(&ctx, &job.payload, job.is_last_attempt())
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::last_commits::JOB, |ctx: Ctx, job: Job| async move {
        cove_core::last_commits::run_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::insights::JOB, |ctx: Ctx, job: Job| async move {
        cove_core::insights::run_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::languages::JOB, |ctx: Ctx, job: Job| async move {
        cove_core::languages::run_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::search::index::JOB, |ctx: Ctx, job: Job| async move {
        cove_core::search::index::run_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(
        cove_core::search::index::SYNC_JOB,
        |ctx: Ctx, _job: Job| async move {
            cove_core::search::index::run_sync_job(&ctx)
                .await
                .map_err(|failure| {
                    if failure.retryable {
                        JobError::retryable(failure.message)
                    } else {
                        JobError::permanent(failure.message)
                    }
                })
        },
    );
    registry.register(
        cove_core::issues::COMMIT_REFS_JOB,
        |ctx: Ctx, job: Job| async move {
            cove_core::issues::run_commit_refs_job(&ctx, &job.payload)
                .await
                .map_err(|failure| {
                    if failure.retryable {
                        JobError::retryable(failure.message)
                    } else {
                        JobError::permanent(failure.message)
                    }
                })
        },
    );
    registry.register(
        cove_core::pulls::mergeability::JOB,
        |ctx: Ctx, job: Job| async move {
            cove_core::pulls::mergeability::run_job(&ctx, &job.payload)
                .await
                .map_err(|failure| {
                    if failure.retryable {
                        JobError::retryable(failure.message)
                    } else {
                        JobError::permanent(failure.message)
                    }
                })
        },
    );
    registry.register(cove_core::migrate::RUN_JOB, |ctx: Ctx, job: Job| async move {
        cove_core::migrate::run_migration_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::lfs::CLEANUP_JOB, |ctx: Ctx, _job: Job| async move {
        cove_core::lfs::cleanup_objects(&ctx, &cove_core::Actor::System)
            .await
            .map(|_| ())
            .map_err(|e| JobError::retryable(e.to_string()))
    });
    registry.register(
        cove_core::mail::incoming::POLL_JOB,
        |ctx: Ctx, _job: Job| async move {
            // Incoming mail (E13.8): replies to notifications become comments.
            let Some(dir) = ctx.mail_policy().incoming_maildir.clone() else {
                return Ok(());
            };
            match cove_core::mail::incoming::poll_maildir(&ctx, &dir).await {
                Ok(report) => {
                    if report != Default::default() {
                        tracing::info!(?report, "incoming mail polled");
                    }
                    Ok(())
                }
                Err(error) => Err(JobError::retryable(error.to_string())),
            }
        },
    );
    registry.register(cove_core::mirrors::TICK_JOB, |ctx: Ctx, _job: Job| async move {
        cove_core::mirrors::run_tick(&ctx)
            .await
            .map(|_| ())
            .map_err(|e| JobError::retryable(e.to_string()))
    });
    registry.register(cove_core::mirrors::PULL_JOB, |ctx: Ctx, job: Job| async move {
        cove_core::mirrors::run_pull_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry.register(cove_core::mirrors::PUSH_JOB, |ctx: Ctx, job: Job| async move {
        cove_core::mirrors::run_push_job(&ctx, &job.payload)
            .await
            .map_err(|failure| {
                if failure.retryable {
                    JobError::retryable(failure.message)
                } else {
                    JobError::permanent(failure.message)
                }
            })
    });
    registry
}

/// The periodic tasks: the purges every `maintenance.interval_secs` and the repository maintenance every
/// `maintenance.repository_interval_secs` (0: none).
pub fn schedules(settings: &Settings) -> Vec<Schedule> {
    let mut schedules = Vec::new();
    if settings.maintenance.interval_secs > 0 {
        schedules.push(Schedule::every(
            NewJob::new(maintenance::JOB_NAME).max_attempts(1),
            Duration::from_secs(settings.maintenance.interval_secs),
        ));
    }
    if settings.maintenance.repository_interval_secs > 0 {
        schedules.push(Schedule::every(
            NewJob::new(cove_core::maintenance::JOB).max_attempts(1),
            Duration::from_secs(settings.maintenance.repository_interval_secs),
        ));
    }
    schedules.push(Schedule::every(
        NewJob::new(cove_core::attachments::CLEANUP_JOB).max_attempts(1),
        ATTACHMENT_CLEANUP_INTERVAL,
    ));
    schedules.push(Schedule::every(
        NewJob::new(cove_core::packages::CLEANUP_JOB).max_attempts(1),
        PACKAGE_CLEANUP_INTERVAL,
    ));
    // Actions (E22.3): tasks whose runner went silent fail, jobs nobody takes are cancelled.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::actions::runs::REAP_JOB)
            .unique(cove_core::actions::runs::REAP_JOB)
            .max_attempts(1),
        ACTIONS_REAP_TICK,
    ));
    // Actions (E22.8, E22.9): expired artifacts, unfinished uploads, unused cache entries.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::actions::events::SCHEDULE_JOB)
            .unique(cove_core::actions::events::SCHEDULE_JOB)
            .max_attempts(1),
        ACTIONS_REAP_TICK,
    ));
    schedules.push(Schedule::every(
        NewJob::new(cove_core::actions::cleanup::CLEANUP_JOB)
            .unique(cove_core::actions::cleanup::CLEANUP_JOB)
            .max_attempts(1),
        ACTIONS_CLEANUP_INTERVAL,
    ));
    // LDAP synchronisation (E04.13): a short tick; the interval of each source decides what runs.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::auth_sources::SYNC_JOB).max_attempts(1),
        LDAP_SYNC_TICK,
    ));
    // The code index (E16.2): a daily pass that queues every repository, so a missed push is made up for;
    // the job does nothing while the instance setting is off.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::search::index::SYNC_JOB)
            .unique(cove_core::search::index::SYNC_JOB)
            .max_attempts(1),
        CODE_INDEX_SYNC,
    ));
    // Incoming mail (E13.8): the job does nothing without `mail.incoming_maildir`.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::mail::incoming::POLL_JOB)
            .unique(cove_core::mail::incoming::POLL_JOB)
            .max_attempts(1),
        Duration::from_secs(60),
    ));
    // Mirrors (E18.2, E18.3): a short tick; the schedule of each mirror decides what runs.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::mirrors::TICK_JOB).max_attempts(1),
        cove_core::mirrors::TICK_EVERY,
    ));
    // Git LFS objects no commit refers to (E19.4): daily; a young object is never removed.
    schedules.push(Schedule::every(
        NewJob::new(cove_core::lfs::CLEANUP_JOB)
            .unique(cove_core::lfs::CLEANUP_JOB)
            .max_attempts(1),
        Duration::from_secs(24 * 3600),
    ));
    schedules
}

/// How often expired artifacts and unused caches are removed.
const ACTIONS_CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);

/// How often the Actions reaper looks for abandoned tasks.
const ACTIONS_REAP_TICK: Duration = Duration::from_secs(60);

/// How often stale attachments are cleaned up.
const ATTACHMENT_CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);
/// How often the package cleanup runs (cleanup rules, unreferenced blobs).
const PACKAGE_CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);
/// How often the job `code_index.sync` queues the repositories.
const CODE_INDEX_SYNC: Duration = Duration::from_secs(24 * 3600);

/// How often the job `ldap.sync` looks for LDAP sources that are due (their intervals are at least 60 s).
const LDAP_SYNC_TICK: Duration = Duration::from_secs(60);

/// The options of the worker pool from the settings.
pub fn options(settings: &Settings) -> Options {
    let jobs = &settings.jobs;
    let mut options = Options::default();
    options.workers = jobs.workers as usize;
    options.shutdown_grace = Duration::from_secs(jobs.shutdown_grace_secs);
    options.poll_interval = Duration::from_millis(jobs.poll_interval_ms.max(1));
    options.lease = Duration::from_secs(jobs.lease_secs.max(1));
    options.backoff_base = Duration::from_secs(jobs.backoff_base_secs);
    options.backoff_max = Duration::from_secs(jobs.backoff_max_secs);
    options.dead_retention = Duration::from_secs(u64::from(jobs.dead_retention_days) * 24 * 3600);
    options
}

/// Starts the workers and the scheduler on the services' clock.
pub async fn start(
    ctx: &Ctx,
    store: cove_store::Store,
    settings: &Settings,
) -> Result<Runner<Ctx>, cove_store::StoreError> {
    let clock = ctx.clone();
    let now: NowFn = Arc::new(move || clock.now());
    Runner::start(
        store,
        ctx.clone(),
        registry(settings),
        schedules(settings),
        now,
        options(settings),
    )
    .await
}
