use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

/// Manages a collection of threads.
///
/// A new thread is created every time all the existing threads are full.
/// Any idle thread will automatically die after a few seconds.
pub struct TaskPool {
    sharing: Arc<Sharing>,
}

struct Sharing {
    // list of the tasks to be done by worker threads
    todo: Mutex<VecDeque<Box<dyn FnMut() + Send>>>,

    // condvar that will be notified whenever a task is added to `todo`
    condvar: Condvar,

    // number of total worker threads running
    active_tasks: AtomicUsize,

    // number of idle worker threads
    waiting_tasks: AtomicUsize,
}

/// Minimum number of active threads.
static MIN_THREADS: usize = 4;

struct Registration<'a> {
    nb: &'a AtomicUsize,
}

impl<'a> Registration<'a> {
    fn new(nb: &'a AtomicUsize) -> Registration<'a> {
        nb.fetch_add(1, Ordering::Release);
        Registration { nb }
    }
}

impl<'a> Drop for Registration<'a> {
    fn drop(&mut self) {
        self.nb.fetch_sub(1, Ordering::Release);
    }
}

impl TaskPool {
    pub fn new() -> TaskPool {
        let pool = TaskPool {
            sharing: Arc::new(Sharing {
                todo: Mutex::new(VecDeque::new()),
                condvar: Condvar::new(),
                active_tasks: AtomicUsize::new(0),
                waiting_tasks: AtomicUsize::new(0),
            }),
        };

        for _ in 0..MIN_THREADS {
            pool.add_thread(None)
        }

        pool
    }

    /// Executes a function in a thread.
    /// If no thread is available, spawns a new one.
    pub fn spawn(&self, code: Box<dyn FnMut() + Send>) {
        let mut queue = self.sharing.todo.lock().unwrap();

        // Keelson patch: queue the task only if an idle thread is left to
        // take it. Tasks already queued but not yet picked up each claim one
        // idle thread (the woken threads need this lock to pop them, so they
        // are still counted as waiting). The upstream check was
        // `waiting_tasks == 0`: with one idle thread and several connections
        // arriving together, all of them were queued for that one thread and
        // the rest waited until some other connection closed, which with
        // keep-alive can take seconds.
        if self.sharing.waiting_tasks.load(Ordering::Acquire) > queue.len() {
            queue.push_back(code);
            self.sharing.condvar.notify_one();
        } else {
            self.add_thread(Some(code));
        }
    }

    fn add_thread(&self, initial_fn: Option<Box<dyn FnMut() + Send>>) {
        let sharing = self.sharing.clone();

        thread::spawn(move || {
            let sharing = sharing;
            let _active_guard = Registration::new(&sharing.active_tasks);

            if let Some(mut f) = initial_fn {
                f();
            }

            loop {
                let mut task: Box<dyn FnMut() + Send> = {
                    let mut todo = sharing.todo.lock().unwrap();

                    let task;
                    loop {
                        if let Some(poped_task) = todo.pop_front() {
                            task = poped_task;
                            break;
                        }
                        let _waiting_guard = Registration::new(&sharing.waiting_tasks);

                        let received =
                            if sharing.active_tasks.load(Ordering::Acquire) <= MIN_THREADS {
                                todo = sharing.condvar.wait(todo).unwrap();
                                true
                            } else {
                                let (new_lock, waitres) = sharing
                                    .condvar
                                    .wait_timeout(todo, Duration::from_millis(5000))
                                    .unwrap();
                                todo = new_lock;
                                !waitres.timed_out()
                            };

                        if !received && todo.is_empty() {
                            return;
                        }
                    }

                    task
                };

                task();
            }
        });
    }
}

impl Drop for TaskPool {
    fn drop(&mut self) {
        self.sharing
            .active_tasks
            .store(999_999_999, Ordering::Release);
        self.sharing.condvar.notify_all();
    }
}

#[cfg(test)]
mod keelson_tests {
    use super::TaskPool;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    // Ten long tasks (like ten kept-alive connections) arriving together must
    // all start at once, even when only some pool threads are idle. With the
    // upstream check they queued behind the idle threads and this waited for
    // ever; the barrier only opens once all ten are running.
    #[test]
    fn simultaneous_tasks_all_start_without_waiting_for_others_to_finish() {
        for _ in 0..20 {
            let pool = TaskPool::new();
            std::thread::sleep(Duration::from_millis(20)); // let the idle threads start waiting
            let started = Arc::new(Barrier::new(11));
            for _ in 0..10 {
                let b = started.clone();
                pool.spawn(Box::new(move || {
                    b.wait();
                }));
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let b = started.clone();
            let t = Instant::now();
            std::thread::spawn(move || {
                b.wait();
                let _ = tx.send(());
            });
            assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "only some of the ten tasks started");
            assert!(t.elapsed() < Duration::from_secs(5));
        }
    }
}
