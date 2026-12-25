//! Work that takes a model minutes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::json::{HttpError, join_failure};

/// Run `work` on a thread of its own. It gets a question to ask now and then:
/// whether to stop, as nobody waits for its result any more.
///
/// # Errors
/// What `work` returns, or that it panicked.
pub async fn run<T: Send + 'static>(
    work: impl FnOnce(&dyn Fn() -> bool) -> Result<T, HttpError> + Send + 'static,
) -> Result<T, HttpError> {
    /// The server drops this future when the connection is closed.
    struct Waiting(Arc<AtomicBool>);
    impl Drop for Waiting {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    let gone = Arc::new(AtomicBool::new(false));
    let _waiting = Waiting(Arc::clone(&gone));
    tokio::task::spawn_blocking(move || work(&|| gone.load(Ordering::Relaxed)))
        .await
        .map_err(|err| join_failure(&err))?
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn work_stops_when_nobody_waits() {
        assert_eq!(run(|stop| Ok(stop())).await.ok(), Some(false));

        let (tell, told) = std::sync::mpsc::channel();
        let work = run(move |stop| {
            while !stop() {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = tell.send("stopped");
            Ok(())
        });
        let waited = tokio::time::timeout(Duration::from_millis(20), work).await;
        assert!(waited.is_err(), "it goes on while somebody waits");
        let told = told.recv_timeout(Duration::from_secs(10));
        assert_eq!(told, Ok("stopped"));
    }
}
