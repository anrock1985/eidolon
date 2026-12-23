//! Один отложенный запрос на игровое окно. Поток сессии не ждёт ответа оконной процедуры.
use crate::run_log::RunLog;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

#[cfg(windows)]
const WORKERS: usize = 4;
const RETRIES: [u64; 4] = [1, 2, 5, 10];

pub(crate) struct Session {
    log: Arc<RunLog>,
    completed: Option<std::sync::mpsc::Sender<()>>,
}

impl Session {
    pub(crate) fn new(log: &Arc<RunLog>) -> Arc<Self> {
        Arc::new(Self {
            log: log.clone(),
            completed: None,
        })
    }

    pub(crate) fn once(log: &Arc<RunLog>) -> (Arc<Self>, std::sync::mpsc::Receiver<()>) {
        let (sender, receiver) = std::sync::mpsc::channel();
        (
            Arc::new(Self {
                log: log.clone(),
                completed: Some(sender),
            }),
            receiver,
        )
    }

    fn notify_once(&self) -> bool {
        if let Some(sender) = &self.completed {
            let _ = sender.send(());
            return true;
        }
        false
    }
}

fn character_title(name: &str) -> Option<Vec<u16>> {
    if name.trim().is_empty() || name.contains(['\0', '\n', '\r']) {
        return None;
    }
    Some(name.encode_utf16().chain([0]).collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Unchanged,
    Confirmed,
    Failed(&'static str, u32),
}

struct Job {
    session: Weak<Session>,
    cancelled: Arc<AtomicBool>,
    pid: u32,
    title: Vec<u16>,
    window: isize,
    due: Instant,
    failures: usize,
    verified: bool,
}

impl Job {
    fn active(&self) -> bool {
        self.session.strong_count() != 0 && !self.cancelled.load(Ordering::Acquire)
    }

    fn finish(&mut self, result: Outcome, elapsed: Duration) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let restored = self.verified && result == Outcome::Confirmed;
        let (name, error, delay) = match result {
            Outcome::Failed(reason, error) => {
                self.failures = self.failures.saturating_add(1);
                (reason, error, RETRIES[self.failures.min(RETRIES.len()) - 1])
            }
            Outcome::Confirmed | Outcome::Unchanged => {
                let quiet = self.verified && self.failures == 0 && result == Outcome::Unchanged;
                self.failures = 0;
                self.verified = true;
                if quiet {
                    self.due = Instant::now() + Duration::from_secs(2);
                    return;
                }
                (
                    if result == Outcome::Confirmed {
                        "confirmed"
                    } else {
                        "unchanged"
                    },
                    0,
                    2,
                )
            }
        };
        self.due = Instant::now() + Duration::from_secs(delay);
        let severity = match self.failures {
            0 => "level=info",
            n if n <= RETRIES.len() => "level=warning",
            _ => "level=error code=ERR-IG-006",
        };
        let _ = session.log.record(format_args!(
            "event=client_title_check pid={} result={name} {severity} win32={error} duration_ms={} failures={} next_s={delay} restored={restored}",
            self.pid, elapsed.as_millis(), self.failures
        ));
    }
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<Vec<Job>>,
    changed: Condvar,
}

impl Queue {
    fn submit(&self, job: Job) {
        let mut jobs = self.jobs.lock().unwrap();
        jobs.retain(Job::active);
        if job.active() {
            jobs.push(job);
            self.changed.notify_one();
        }
    }

    fn next(&self) -> Job {
        let mut jobs = self.jobs.lock().unwrap();
        loop {
            jobs.retain(Job::active);
            let Some((index, job)) = jobs.iter().enumerate().min_by_key(|(_, job)| job.due) else {
                jobs = self.changed.wait(jobs).unwrap();
                continue;
            };
            let wait = job.due.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return jobs.swap_remove(index);
            }
            jobs = self.changed.wait_timeout(jobs, wait).unwrap().0;
        }
    }

    fn run_one(&self, check: impl FnOnce(&mut Job) -> Outcome) {
        let mut job = self.next();
        if job.active() {
            let start = Instant::now();
            let result = check(&mut job);
            if job.active() {
                job.finish(result, start.elapsed());
                if !job
                    .session
                    .upgrade()
                    .is_some_and(|session| session.notify_once())
                {
                    self.submit(job);
                }
            }
        }
    }
}

#[cfg(windows)]
pub(crate) fn schedule(session: Weak<Session>, cancelled: Arc<AtomicBool>, pid: u32, name: &str) {
    use std::sync::OnceLock;
    static POOL: OnceLock<Option<Arc<Queue>>> = OnceLock::new();
    let Some(owner) = session.upgrade() else {
        return;
    };
    let Some(title) = character_title(name) else {
        let _ = owner.log.record(format_args!(
            "event=client_title_check pid={pid} result=missing_name level=error code=ERR-IG-006"
        ));
        owner.notify_once();
        return;
    };
    let queue = POOL.get_or_init(|| {
        let queue = Arc::new(Queue::default());
        let mut started = 0;
        for index in 0..WORKERS {
            let worker = queue.clone();
            let thread = std::thread::Builder::new()
                .name(format!("title-{index}"))
                .spawn(move || loop {
                    worker.run_one(check);
                });
            if thread.is_ok() {
                started += 1;
            }
        }
        (started > 0).then_some(queue)
    });
    let Some(queue) = queue else {
        let _ = owner.log.record(format_args!(
            "event=client_title_check pid={pid} result=pool_unavailable level=error code=ERR-IG-006"
        ));
        owner.notify_once();
        return;
    };
    queue.submit(Job {
        session,
        cancelled,
        pid,
        title,
        window: 0,
        due: Instant::now(),
        failures: 0,
        verified: false,
    });
}

#[cfg(windows)]
fn check(job: &mut Job) -> Outcome {
    use crate::launch::windows::{is_main, main_window};
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError, ERROR_TIMEOUT, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let cached = job.window as HWND;
    let valid = !cached.is_null() && is_main(cached, job.pid);
    let window = if valid {
        cached
    } else {
        let Some(window) = main_window(job.pid) else {
            job.window = 0;
            return Outcome::Failed(
                if cached.is_null() {
                    "window_unresolved"
                } else {
                    "window_lost"
                },
                0,
            );
        };
        job.window = window as isize;
        window
    };

    let mut actual = vec![0; job.title.len() + 1];
    let mut matches = || {
        let length = unsafe { GetWindowTextW(window, actual.as_mut_ptr(), actual.len() as i32) };
        actual[..length as usize] == job.title[..job.title.len() - 1]
    };
    if matches() {
        return Outcome::Unchanged;
    }
    // Кеш ускоряет чтение. Перед записью исключаем второе основное окно того же PID.
    if valid && main_window(job.pid) != Some(window) {
        job.window = 0;
        return Outcome::Failed("window_unresolved", 0);
    }
    if !job.active() || !is_main(window, job.pid) {
        job.window = 0;
        return Outcome::Failed("window_lost", 0);
    }

    let mut result = 0;
    let (sent, error) = unsafe {
        SetLastError(0);
        let sent = SendMessageTimeoutW(
            window,
            WM_SETTEXT,
            0,
            job.title.as_ptr() as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            2000,
            &mut result,
        );
        (sent, GetLastError())
    };
    if !is_main(window, job.pid) {
        job.window = 0;
        Outcome::Failed("window_lost", error)
    } else if matches() {
        Outcome::Confirmed
    } else if sent == 0 && error == ERROR_TIMEOUT {
        Outcome::Failed("timeout", error)
    } else if sent == 0 {
        Outcome::Failed("send_failed", error)
    } else if result == 0 {
        Outcome::Failed("rejected", 0)
    } else {
        Outcome::Failed("unconfirmed", 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn job(session: &Arc<Session>, pid: u32) -> Job {
        Job {
            session: Arc::downgrade(session),
            cancelled: Arc::default(),
            pid,
            title: character_title("Лучник").unwrap(),
            window: 0,
            due: Instant::now(),
            failures: 0,
            verified: false,
        }
    }

    fn session(test: &str) -> (Arc<Session>, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("eidolon-title-{}-{test}.log", std::process::id()));
        let log = Arc::new(RunLog::create(&path).unwrap());
        (Session::new(&log), path)
    }

    #[test]
    fn title_uses_the_world_name_without_metadata() {
        let title = character_title("Лучник").unwrap();
        assert_eq!(title.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&title[..title.len() - 1]).unwrap(),
            "Лучник"
        );
        for invalid in ["", " ", "name\0suffix", "a\nb"] {
            assert!(character_title(invalid).is_none());
        }
    }

    #[test]
    fn retries_escalate_then_reset_without_logging_the_name() {
        let (owner, path) = session("retries");
        let mut job = job(&owner, 7);
        for delay in [1, 2, 5, 10, 10] {
            let start = Instant::now();
            job.finish(Outcome::Failed("timeout", 1460), Duration::from_secs(2));
            assert!(job.due >= start + Duration::from_secs(delay));
            assert!(job.due <= Instant::now() + Duration::from_secs(delay));
        }
        job.finish(Outcome::Confirmed, Duration::ZERO);
        job.finish(Outcome::Unchanged, Duration::ZERO);
        job.finish(Outcome::Confirmed, Duration::ZERO);
        job.finish(Outcome::Failed("unconfirmed", 0), Duration::ZERO);
        assert_eq!(job.failures, 1);
        drop(owner);
        let log = std::fs::read_to_string(&path).unwrap();
        assert_eq!(log.matches("level=warning").count(), 5);
        assert_eq!(log.matches("ERR-IG-006").count(), 1);
        assert_eq!(log.matches("restored=true").count(), 1);
        assert!(!log.contains("Лучник"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn one_shot_notifies_after_logging_and_does_not_retry() {
        let (owner, path) = session("once");
        let (once, done) = Session::once(&owner.log);
        let queue = Queue::default();
        queue.submit(job(&once, 4));
        queue.run_one(|_| Outcome::Failed("rejected", 0));
        done.try_recv().unwrap();
        assert!(queue.jobs.lock().unwrap().is_empty());
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("result=rejected"));
        drop(once);
        drop(owner);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn slow_window_does_not_hold_the_queue_and_cancellation_discards_retries() {
        let (owner, path) = session("parallel");
        let queue = Queue::default();
        let slow = job(&owner, 1);
        let cancel = slow.cancelled.clone();
        queue.submit(slow);
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                queue.run_one(move |job| {
                    assert_eq!(job.pid, 1);
                    started.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                    Outcome::Failed("timeout", 1460)
                });
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            let mut later = job(&owner, 2);
            later.due += Duration::from_secs(30);
            queue.submit(later);
            queue.submit(job(&owner, 3));
            queue.run_one(|job| {
                assert_eq!(job.pid, 3);
                assert_eq!(job.window, 0);
                assert_eq!(job.title.last(), Some(&0));
                Outcome::Confirmed
            });
            cancel.store(true, Ordering::Release);
            release.send(()).unwrap();
        });
        assert_eq!(queue.jobs.lock().unwrap().len(), 2);
        drop(owner);
        let (next, next_path) = session("next");
        queue.submit(job(&next, 4));
        assert_eq!(queue.jobs.lock().unwrap().len(), 1);
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(log.contains("pid=3"));
        assert!(!log.contains("pid=1"));
        drop(next);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(next_path).unwrap();
    }
}
