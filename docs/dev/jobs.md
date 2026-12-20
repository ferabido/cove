# Background jobs

Work that must not be lost and need not be done inside the request runs as a **job**: a row in the
`jobs` table of the database (migrations 0047 and 0048), executed by a pool of workers in the server
process. There is no external broker. Mail, webhooks, mirrors and LDAP synchronisation build on it.

| Crate | Holds |
|---|---|
| `cove-store` (`jobs.rs`) | all SQL: the queue, the schedules; `NewJob` |
| `cove-jobs` | the runtime: `Registry`, `Runner` (workers, retries, leases, shutdown), `Schedule` (periodic tasks) |
| `cove-core` (`jobs.rs`) | `uow.enqueue` for services, `enqueue`, and the administrators' functions `list_jobs`, `job_counts`, `get_job`, `retry_job`, `delete_job` |
| `cove-mcp` (`tools/jobs.rs`) | the tools `list_jobs`, `get_job_counts`, `retry_job`, `delete_job` (toolset `admin`) |
| `ferabido-cove` (`jobs.rs`) | the wiring: handlers, schedules, settings; started and stopped with the instance |

`cove-jobs` is generic over the application context `C` (the services' `Ctx` in the server) and depends
on `cove-store` only; `cove-core` does not depend on it.

## Queue a job

Inside a service, in the unit of work of the change that causes the job, so both commit together and a
rolled-back command leaves no job:

```rust
let mut uow = ctx.write(actor).await?;
// ... the change ...
uow.enqueue(
    &NewJob::new("mail.send")
        .payload(&MailPayload { to, subject, body })?   // any Serialize; JSON in the table
        .unique(format!("welcome:{user_id}"))            // optional: not queued twice while pending/running
        .priority(5)                                     // optional: higher runs first (default 0)
        .delay(Duration::from_secs(60))                  // optional: or .run_at(timestamp)
        .max_attempts(5),                                // optional: default 8
).await?;
uow.commit().await?;
```

`NewJob` is re-exported as `cove_core::jobs::NewJob`. `uow.enqueue` returns `Enqueued::Queued(id)` or
`Enqueued::Duplicate(id)` (a job with the same unique key is pending or running; a dead one does not
count). Code without a unit of work (a handler queueing a follow-up) calls
`cove_core::jobs::enqueue(ctx, &Actor::System, &job)`.

New jobs are picked up within `jobs.poll_interval_ms` (default 1 s).

## Write a handler

A handler is a plain async function (or closure) from the context and the job to a result. Register it by
name in `ferabido_cove::jobs::registry()`:

```rust
registry.register("mail.send", |ctx: Ctx, job: Job| async move {
    let mail: MailPayload = job.payload()?;           // a payload that does not parse is a permanent error
    match deliver(&ctx, &mail).await {
        Ok(()) => Ok(()),
        Err(e) if e.is_temporary() => Err(JobError::retryable(e)),
        Err(e) => Err(JobError::permanent(e)),
    }
});
```

`Job` has `id`, `name`, `payload` (JSON text; `job.payload::<T>()` parses it), `attempt` (from 1),
`max_attempts` and `is_last_attempt()`.

| Result | Effect |
|---|---|
| `Ok(())` | the job is deleted |
| `JobError::retryable(msg)` | again after a backoff (`jobs.backoff_base_secs` doubling per attempt, up to `jobs.backoff_max_secs`, spread by 20 %); after `max_attempts` the job is **dead** |
| `JobError::retry_after(msg, d)` | the same, with the wait `d` (a `Retry-After`) |
| `JobError::permanent(msg)` | dead at once |
| panic | counted as a retryable failure |
| no handler for the name | dead at once (retry it after deploying the handler) |

The message is stored as `last_error`. Do not put secrets in it. Handlers must be idempotent: a job can run
twice (a crash after the effect, before the job was deleted).

## Life of a job

`pending` (waiting for `run_at`) -> `running` (leased by a worker until `lease_until`; the worker renews the
lease every third of `jobs.lease_secs`) -> deleted on success, or `pending` again after a failure, or `dead`.

- A worker takes the due job with the highest priority, then the oldest `run_at`. A claim is a single
  write transaction, so workers never take the same job.
- A crash: at the next start every job still `running` is made pending again (the interrupted attempt
  counts, so a job that kills the process every time ends up dead). A hung worker loses its job when the
  lease expires.
- Dead jobs stay with their last error for `jobs.dead_retention_days` (a built-in daily task purges them).
  Administrators inspect them with `list_jobs`, and use `retry_job` (fresh attempts) or `delete_job`.
- Shutdown (`Runner::stop`, called by `Instance::shutdown`): workers stop taking jobs and the server waits for
  running ones for `jobs.shutdown_grace_secs`. Jobs still running are interrupted and are pending again,
  the interrupted attempt does not count. The handler task is aborted, so it must not hold anything that
  cannot be dropped at an await point.

## Periodic tasks

`ferabido_cove::jobs::schedules()` lists `Schedule::every(NewJob::new("name"), interval)` (with a jitter of up
to a tenth of the interval, `.jitter(d)` to change it). The scheduler queues the job when it is due, as a
unique job (a run that still waits or runs is not queued twice) and stores `last_run_at` and `next_run_at`
in `job_schedules`, so:

- the first run is one interval after the task first appears (start-up stays fast);
- a restart does not run a task twice, and after downtime an overdue task runs once;
- tasks that are no longer listed lose their stored schedule.

The periodic maintenance (`maintenance.interval_secs`: session, account, audit, security log, OAuth client
and repository trash purges) is the task `maintenance.purge`; its handler calls `maintenance::run_once`.
LDAP synchronisation is the task `ldap.sync` (every 60 seconds; the handler runs the sources that are due, see
`docs/dev/auth-sources.md`). The job `issues.commit_refs` (queued by the push event, unique per push) applies closing keywords and reference entries of pushed commits, see `docs/dev/closing-keywords.md`. The same mechanism will carry certificate renewal and mirror syncs.

## Metrics

- `cove_core::jobs::job_counts` / tool `get_job_counts`: jobs by name and state (pending, running, dead).
- `Instance::job_metrics()` (and `Runner::metrics()`): attempts started, succeeded, retried, dead and
  panicked since the start. There is no metrics endpoint yet; this is what one will export.

## Configuration

`jobs.workers`, `jobs.shutdown_grace_secs`, `jobs.poll_interval_ms`, `jobs.lease_secs`,
`jobs.backoff_base_secs`, `jobs.backoff_max_secs`, `jobs.dead_retention_days`: see `docs/config.md`.

## Tests

Tests of the runtime are in `crates/cove-jobs/tests/jobs.rs` (restart, crash recovery, retries and dead jobs,
uniqueness, shutdown, delayed jobs with a hand-moved clock, concurrent workers, rollback, the scheduler).
`Runner::start` takes the clock as a function, so tests move time by hand (the services' `ManualClock` works:
`Arc::new(move || ctx.now())`). A handler test needs no runner: call the handler function with a `Job`.
