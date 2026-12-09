use super::{App, Manager, Refusal};
use keelson_core::{connectors, iso, new_id, push, unix_millis};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const INTERVAL_SECONDS: u64 = connectors::service::JOB_INTERVAL_SECONDS;
const STALL_AFTER_MS: u64 = 120_000;
const RUNNING_TICK_LIMIT_MS: u64 = 10 * 60 * 1000;
const MAX_BACKOFF_SECONDS: u64 = 300;

#[derive(Default)]
pub(super) struct Jobs {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
pub(super) struct State {
    started_at: Option<u64>,
    last_tick_started: Option<u64>,
    last_tick_finished: Option<u64>,
    last_error: Option<JobError>,
    pub(super) stalled_since: Option<u64>,
    restarts: u64,
    pub(super) send_last_run: Option<u64>,
    next_tick: Option<u64>,
    next_delay: u64,
    requested: bool,
    worker: Option<JoinHandle<()>>,
    watchdog: Option<JoinHandle<()>>,
    alerts: VecDeque<Alert>,
}

struct JobError {
    message: String,
    at: u64,
}

#[derive(Clone)]
struct Alert {
    id: String,
    stalled: bool,
}

impl State {
    fn observe(&mut self, now: u64) {
        let Some(last) = self.last_tick_finished.or(self.started_at) else {
            return;
        };
        let overdue = match self.last_tick_started {
            Some(started)
                if self
                    .last_tick_finished
                    .is_none_or(|finished| started > finished) =>
            {
                now.saturating_sub(started) > RUNNING_TICK_LIMIT_MS
            }
            _ => {
                let next = self
                    .next_tick
                    .unwrap_or_else(|| last.saturating_add(INTERVAL_SECONDS * 1000));
                now.saturating_sub(next) > STALL_AFTER_MS
            }
        };
        if overdue && self.stalled_since.is_none() {
            self.stalled_since = Some(last);
            self.alerts.push_back(Alert {
                id: new_id(),
                stalled: true,
            });
        }
    }

    fn finish(&mut self, at: u64, failed: bool) -> Duration {
        self.last_tick_finished = Some(at);
        if self.stalled_since.take().is_some() {
            self.alerts.push_back(Alert {
                id: new_id(),
                stalled: false,
            });
        }
        let delay = if failed {
            self.next_delay.max(INTERVAL_SECONDS)
        } else {
            INTERVAL_SECONDS
        };
        self.next_delay = if failed {
            (delay * 2).min(MAX_BACKOFF_SECONDS)
        } else {
            INTERVAL_SECONDS
        };
        self.next_tick = Some(at.saturating_add(delay * 1000));
        Duration::from_secs(delay)
    }
}

impl Jobs {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run_tick(&self, clock: impl Fn() -> u64, tick: impl FnOnce() -> bool) -> Duration {
        let started = clock();
        {
            let mut state = self.lock();
            state.requested = false;
            state.last_tick_started = Some(started);
            state.next_tick = None;
        }
        let failed = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(tick)) {
            Ok(failed) => failed,
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                self.error(format!("Background job panicked: {message}"), clock());
                true
            }
        };
        self.lock().finish(clock(), failed)
    }

    fn error(&self, message: String, at: u64) {
        let message: String = message.chars().take(500).collect();
        eprintln!("keelson: {message}");
        self.lock().last_error = Some(JobError { message, at });
    }

    fn deliver_alerts(&self, mut notify: impl FnMut(&Alert) -> bool) {
        loop {
            let alert = self.lock().alerts.front().cloned();
            let Some(alert) = alert else { break };
            if !notify(&alert) {
                break;
            }
            self.lock().alerts.pop_front();
        }
    }
}

impl Manager {
    /// Start the supervisor once. The worker and every replacement are tracked under one lock.
    pub fn start(&self) {
        let jobs = &self.0.jobs;
        let mut state = jobs.lock();
        if state.started_at.is_some() {
            return;
        }
        state.started_at = Some(unix_millis());
        let watchdog = self.ensure_watchdog(&mut state);
        let worker = self.ensure_worker(&mut state);
        drop(state);
        if let Err(e) = watchdog.and(worker) {
            jobs.error(e.2, unix_millis());
        }
    }

    fn ensure_watchdog(&self, state: &mut State) -> Result<(), Refusal> {
        if state
            .watchdog
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            return Ok(());
        }
        let me = self.clone();
        let watchdog = thread::Builder::new()
            .name("keelson-jobs-watchdog".into())
            .spawn(move || loop {
                thread::sleep(Duration::from_secs(INTERVAL_SECONDS));
                me.watch_jobs(unix_millis());
            })
            .map_err(|e| {
                (
                    503,
                    "jobs_unavailable",
                    format!("Cannot start background jobs watchdog: {e}"),
                )
            })?;
        state.watchdog = Some(watchdog);
        Ok(())
    }

    fn ensure_worker(&self, state: &mut State) -> Result<bool, Refusal> {
        if state
            .worker
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            return Ok(false);
        }
        let me = self.clone();
        let worker = thread::Builder::new()
            .name("keelson-jobs".into())
            .spawn(move || {
                let jobs = &me.0.jobs;
                loop {
                    let delay = jobs.run_tick(unix_millis, || me.tick());
                    drop(
                        jobs.wake
                            .wait_timeout_while(jobs.lock(), delay, |state| !state.requested)
                            .unwrap_or_else(|e| e.into_inner()),
                    );
                }
            })
            .map_err(|e| {
                (
                    503,
                    "jobs_unavailable",
                    format!("Cannot start background jobs: {e}"),
                )
            })?;
        if let Some(previous) = state.worker.replace(worker) {
            let _ = previous.join();
            state.restarts += 1;
            eprintln!("keelson: background jobs restarted");
        }
        Ok(true)
    }

    fn watch_jobs(&self, now: u64) {
        let jobs = &self.0.jobs;
        let result = {
            let mut state = jobs.lock();
            state.observe(now);
            self.ensure_worker(&mut state)
        };
        if let Err(e) = result {
            jobs.error(e.2, now);
        }
        self.notify_job_alerts();
    }

    fn notify_job_alerts(&self) {
        self.0.jobs.deliver_alerts(|alert| {
            let Ok(db) = crate::backends::open(&self.0.db) else { return false };
            let (title, body) = if alert.stalled {
                ("Sending and mail sync stopped", "Open Background jobs in Settings → Connectors to check the worker and send queue.")
            } else {
                ("Sending and mail sync running again", "The background worker is processing jobs again.")
            };
            push::notify_admins_checked(&db, &format!("background-jobs-{}", alert.id), title, body, "#/Connectors?section=background-jobs").is_ok()
        });
    }

    pub(super) fn restart_jobs(&self) -> Result<Value, Refusal> {
        let jobs = &self.0.jobs;
        let mut state = jobs.lock();
        if state.started_at.is_none() {
            return Err((
                409,
                "jobs_not_started",
                "Background jobs run in keelson serve".into(),
            ));
        }
        self.ensure_watchdog(&mut state)?;
        let respawned = self.ensure_worker(&mut state)?;
        state.requested = true;
        jobs.wake.notify_one();
        Ok(json!({"requested": true, "respawned": respawned}))
    }

    pub(super) fn background_jobs(&self, app: &App) -> Value {
        let (mut out, stalled, send_last_run, next_tick) = {
            let state = self.0.jobs.lock();
            let stalled = state.stalled_since.is_some();
            let label = if stalled {
                "stalled"
            } else if state.last_tick_started.is_some() {
                "running"
            } else {
                "not_started"
            };
            let last_error = state
                .last_error
                .as_ref()
                .map(|error| json!({"message": error.message, "at": error.at}));
            (
                json!({
                    "state": label, "last_tick": state.last_tick_finished, "interval_seconds": INTERVAL_SECONDS,
                    "stalled_since": state.stalled_since, "last_error": last_error, "restarts": state.restarts,
                }),
                stalled,
                state.send_last_run,
                state.next_tick,
            )
        };
        if let Some(free) = disk_free(self.data_dir()) {
            out["disk_free_bytes"] = json!(free);
        }

        let queue = connectors::sending::waiting(&app.db).ok();
        let mut rows = Vec::new();
        let now = unix_millis();
        for (entity, def) in app.contract["entities"].as_object().into_iter().flatten() {
            if connectors::sending::connector_of(def).is_some() {
                let queued = queue
                    .as_ref()
                    .map(|q| q.get(entity).map_or(0, |row| row.waiting));
                let status = if stalled {
                    "stalled"
                } else if queued.is_some_and(|n| n > 0) {
                    "waiting"
                } else {
                    "ok"
                };
                rows.push(
                    json!({"kind": "send", "entity": entity, "last_run": send_last_run.map(iso),
                    "next_run": next_tick.map(iso), "status": status, "waiting": queued}),
                );
            }
            if let Some(connector) = connectors::source_of(def) {
                let state = self.state(entity);
                let enabled = self
                    .raw(entity)
                    .is_ok_and(|raw| self.blocked(entity, connector, &raw).is_none());
                let next = enabled.then(|| state.next_run.or(next_tick)).flatten();
                let status = if stalled && enabled {
                    "stalled"
                } else if next.is_some_and(|t| now.saturating_sub(t) > INTERVAL_SECONDS * 1000) {
                    "overdue"
                } else {
                    "ok"
                };
                rows.push(
                    json!({"kind": "sync", "entity": entity, "last_run": state.last_run,
                    "next_run": next.map(iso), "status": status, "enabled": enabled}),
                );
            }
        }
        out["queue"] = match queue {
            Some(queue) => json!({"waiting": queue.values().map(|row| row.waiting).sum::<i64>(),
                "oldest_at": queue.values().map(|row| &row.oldest_at).min()}),
            None => json!({"waiting": null, "oldest_at": null}),
        };
        out["rows"] = json!(rows);
        out
    }

    pub(super) fn job_error(&self, message: String, at: u64) {
        self.0.jobs.error(message, at);
    }

    #[cfg(test)]
    pub(crate) fn simulate_jobs_stall(&self, last_finished: u64) {
        let mut state = self.0.jobs.lock();
        state.started_at = Some(last_finished);
        state.last_tick_started = Some(last_finished);
        state.finish(last_finished, false);
        state.observe(last_finished + INTERVAL_SECONDS * 1000 + STALL_AFTER_MS + 1);
    }
}

#[cfg(unix)]
fn disk_free(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the output on success. f_bavail is space available to this process's user.
    if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
}

#[cfg(not(unix))]
fn disk_free(_: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use keelson_core::params;

    #[test]
    fn panic_is_recorded_and_the_worker_keeps_ticking() {
        let jobs = Jobs::default();
        thread::spawn(move || {
            let turns = [
                jobs.run_tick(|| 1000, || panic!("disk full")),
                jobs.run_tick(|| 2000, || true),
                jobs.run_tick(|| 3000, || false),
                jobs.run_tick(|| 4000, || true),
            ];
            assert_eq!(turns.map(|delay| delay.as_secs()), [30, 60, 30, 30]);
            let state = jobs.lock();
            assert_eq!(state.last_tick_started, Some(4000));
            assert_eq!(state.last_tick_finished, Some(4000));
            let error = state.last_error.as_ref().unwrap();
            assert!(error.message.contains("disk full"));
            assert_eq!(error.at, 1000);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn watchdog_allows_two_minutes_past_the_next_tick_and_clears_on_recovery() {
        let jobs = Jobs::default();
        jobs.run_tick(|| 1_000, || false);
        let mut state = jobs.lock();
        state.observe(151_000);
        assert_eq!(state.stalled_since, None);
        state.observe(151_001);
        assert_eq!(state.stalled_since, Some(1_000));
        state.observe(152_000);
        assert_eq!(state.alerts.len(), 1);
        drop(state);
        jobs.run_tick(|| 153_000, || false);
        let state = jobs.lock();
        assert_eq!(state.stalled_since, None);
        assert_eq!(state.alerts.len(), 2);
        assert!(!state.alerts[1].stalled);
    }

    #[test]
    fn repeated_errors_cap_exponential_backoff_at_five_minutes() {
        let jobs = Jobs::default();
        let delays = [1000, 31_000, 91_000, 211_000, 451_000, 751_000]
            .map(|now| jobs.run_tick(|| now, || true).as_secs());
        assert_eq!(delays, [30, 60, 120, 240, 300, 300]);
    }

    #[test]
    fn watchdog_respects_five_minute_backoff() {
        let mut state = State {
            next_delay: 300,
            ..State::default()
        };
        assert_eq!(state.finish(1_000, true), Duration::from_secs(300));
        state.observe(201_000);
        assert_eq!(state.stalled_since, None);
        state.observe(421_000);
        assert_eq!(state.stalled_since, None);
        state.observe(421_001);
        assert_eq!(state.stalled_since, Some(1_000));
    }

    #[test]
    fn watchdog_allows_ten_minutes_for_an_active_tick() {
        for last_finished in [None, Some(2_000)] {
            let mut state = State {
                started_at: Some(1_000),
                last_tick_started: Some(31_000),
                last_tick_finished: last_finished,
                ..State::default()
            };
            state.observe(31_000 + 5 * 60_000);
            assert_eq!(state.stalled_since, None);
            state.observe(31_000 + 10 * 60_000);
            assert_eq!(state.stalled_since, None);
            state.observe(31_000 + 11 * 60_000);
            assert_eq!(state.stalled_since, last_finished.or(state.started_at));
        }
    }

    #[test]
    fn watchdog_falls_back_to_the_normal_interval_without_a_scheduled_tick() {
        for last_finished in [None, Some(2_000)] {
            let mut state = State {
                started_at: Some(1_000),
                last_tick_started: last_finished,
                last_tick_finished: last_finished,
                ..State::default()
            };
            let last = last_finished.unwrap_or(1_000);
            state.observe(last + 150_000);
            assert_eq!(state.stalled_since, None);
            state.observe(last + 150_001);
            assert_eq!(state.stalled_since, Some(last));
        }
    }

    #[test]
    fn a_sync_failure_is_recorded_without_backing_off_the_tick() {
        use crate::connector_m365_tests::{CONTRACT, MAILBOX, SECRET};

        let scratch = crate::backup::Scratch::new(&std::env::temp_dir()).unwrap();
        let contract = scratch.0.join("contract.yaml");
        std::fs::write(&contract, CONTRACT).unwrap();
        let db_path = scratch.0.join("keelson.db");
        // A directory at the database path makes the sync fail before it contacts Microsoft.
        std::fs::create_dir(&db_path).unwrap();
        let manager = Manager::new(contract.to_str().unwrap(), db_path.to_str().unwrap());
        manager
            .update(
                "Mail",
                &json!({
                    "auth": "app", "tenant_id": "tenant-1", "client_id": "client-1",
                    "client_secret": SECRET, "mailbox": MAILBOX, "start_date": "2026-11-01",
                    "enabled": true,
                }),
            )
            .unwrap();

        let jobs = &manager.0.jobs;
        jobs.run_tick(|| 1_000, || true);
        let delay = jobs.run_tick(|| 31_000, || manager.tick());
        assert_eq!(delay, Duration::from_secs(30));
        let state = jobs.lock();
        assert_eq!(state.next_tick, Some(61_000));
        assert_eq!(
            state.last_error.as_ref().unwrap().message,
            "Mail sync: the database could not be opened"
        );
    }

    #[test]
    fn stalled_and_recovered_pushes_retry_atomically_and_only_enqueue_once() {
        let scratch = crate::backup::Scratch::new(&std::env::temp_dir()).unwrap();
        let contract = scratch.0.join("contract.yaml");
        let db_path = scratch.0.join("keelson.db");
        let manager = Manager::new(contract.to_str().unwrap(), db_path.to_str().unwrap());
        let db = crate::open_db(db_path.to_str().unwrap()).unwrap();
        push::ensure(&db).unwrap();
        db.execute_batch("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES
            ('admin', 'owner', '', '', 1, '2026-01-01'), ('staff', 'use', '', '', 1, '2026-01-01');
            INSERT INTO _push_subscriptions (id, \"user\", endpoint, p256dh, auth) VALUES
            ('admin-device', 'admin', 'https://example.test/admin', '', ''), ('staff-device', 'staff', 'https://example.test/staff', '', '');
            CREATE TRIGGER push_write_failure BEFORE INSERT ON _push_outbox BEGIN SELECT RAISE(ABORT, 'disk full'); END;").unwrap();
        manager.simulate_jobs_stall(1_000);
        manager.notify_job_alerts();
        assert_eq!(manager.0.jobs.lock().alerts.len(), 1);
        let count = |sql| {
            db.query_row(sql, params![], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(count("SELECT COUNT(*) FROM _notifications"), 0);
        db.execute_batch("DROP TRIGGER push_write_failure").unwrap();
        manager.notify_job_alerts();
        manager.notify_job_alerts();
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM _notifications WHERE title = 'Sending and mail sync stopped'"
            ),
            1
        );
        manager.0.jobs.run_tick(|| 151_000, || false);
        manager.notify_job_alerts();
        manager.notify_job_alerts();
        assert_eq!(count("SELECT COUNT(*) FROM _notifications WHERE title = 'Sending and mail sync running again'"), 1);
        assert_eq!(
            count("SELECT COUNT(*) FROM _push_outbox WHERE subscription_id = 'admin-device'"),
            2
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM _push_outbox WHERE subscription_id = 'staff-device'"),
            0
        );
    }
}
