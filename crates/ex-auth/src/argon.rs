//! The one way to an Argon2 password check: off the async workers, and only so many at a time.
//!
//! A check takes 19 MiB and tens of milliseconds of a core. Unlimited, a flood of wrong passwords would run one on each of
//! tokio's 512 blocking threads (about 10 GB, and the message files wait for the same threads). More at a time than there are
//! cores finishes nothing sooner.

use crate::AuthError;
use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::Semaphore;

static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 32))));

/// How long a sign-in waits for its turn before it is told to come back later.
const WAIT: Duration = Duration::from_secs(10);

/// Runs `check` when a slot is free; `Unavailable` (a temporary failure, not a wrong password) when none is in time.
pub(crate) async fn run<T: Send + 'static>(check: impl FnOnce() -> T + Send + 'static) -> Result<T, AuthError> {
    run_in(&SLOTS, WAIT, check).await
}

async fn run_in<T: Send + 'static>(slots: &Arc<Semaphore>, wait: Duration, check: impl FnOnce() -> T + Send + 'static) -> Result<T, AuthError> {
    let Ok(Ok(slot)) = tokio::time::timeout(wait, slots.clone().acquire_owned()).await else {
        tracing::warn!("sign-in put off: too many password checks are running");
        return Err(AuthError::Unavailable);
    };
    // The slot goes with the check, not with the caller: a client that hangs up does not stop the check.
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        check()
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "password check failed to run");
        AuthError::Unavailable
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    #[tokio::test]
    async fn no_more_checks_than_slots_run_at_a_time() {
        let slots = Arc::new(Semaphore::new(2));
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let all = (0..12).map(|i| {
            let (slots, now, most) = (slots.clone(), now.clone(), most.clone());
            tokio::spawn(async move {
                run_in(&slots, Duration::from_secs(30), move || {
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(5));
                    now.fetch_sub(1, Ordering::SeqCst);
                    i
                })
                .await
                .unwrap()
            })
        });
        let mut done = Vec::new();
        for t in all.collect::<Vec<_>>() {
            done.push(t.await.unwrap());
        }
        assert_eq!(done, (0..12).collect::<Vec<_>>());
        assert!(most.load(Ordering::SeqCst) <= 2);
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_keeps_its_slot_until_the_check_ends() {
        let slots = Arc::new(Semaphore::new(1));
        let (started, running) = mpsc::channel();
        let (finish, wait) = mpsc::channel::<()>();
        let s = slots.clone();
        let client = tokio::spawn(async move {
            run_in(&s, Duration::from_secs(30), move || {
                started.send(()).unwrap();
                let _ = wait.recv();
            })
            .await
        });
        tokio::task::spawn_blocking(move || running.recv().unwrap()).await.unwrap();
        client.abort();
        let _ = client.await;
        assert!(matches!(run_in(&slots, Duration::from_millis(20), || ()).await, Err(AuthError::Unavailable)));
        finish.send(()).unwrap();
        assert!(run_in(&slots, Duration::from_secs(30), || ()).await.is_ok());
    }
}
