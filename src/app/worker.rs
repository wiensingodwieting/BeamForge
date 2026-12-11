//! At most one running job and one replacement. Never waits on a live thread in UI.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
};

struct Running<R> {
    cancelled: Arc<AtomicBool>,
    handle: JoinHandle<Result<R, String>>,
}

pub(crate) struct Latest<T, R> {
    run: fn(T, &AtomicBool) -> Result<R, String>,
    running: Option<Running<R>>,
    pending: Option<T>,
    error: Option<String>,
}

impl<T: Send + 'static, R: Send + 'static> Latest<T, R> {
    pub(crate) fn new(run: fn(T, &AtomicBool) -> Result<R, String>) -> Self {
        Self {
            run,
            running: None,
            pending: None,
            error: None,
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.pending = None;
        self.error = None;
        if let Some(job) = &self.running {
            job.cancelled.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn request(&mut self, input: T) {
        self.cancel();
        self.pending = Some(input);
        self.start_pending();
    }

    fn start_pending(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(input) = self.pending.take() else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let run = self.run;
        match thread::Builder::new()
            .name("beamforge-catalog".into())
            .spawn(move || run(input, &flag))
        {
            Ok(handle) => self.running = Some(Running { cancelled, handle }),
            Err(e) => self.error = Some(format!("Cannot start background job: {e}")),
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Result<R, String>> {
        if let Some(error) = self.error.take() {
            return Some(Err(error));
        }
        if !self
            .running
            .as_ref()
            .is_some_and(|job| job.handle.is_finished())
        {
            return None;
        }
        let job = self.running.take()?;
        let result = job
            .handle
            .join()
            .unwrap_or_else(|_| Err("Background job panicked".into()));
        if job.cancelled.load(Ordering::Relaxed) {
            self.start_pending();
            return self.error.take().map(Err);
        }
        Some(result)
    }
}

impl<T, R> Drop for Latest<T, R> {
    fn drop(&mut self) {
        if let Some(job) = &self.running {
            job.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn only_latest_result_is_delivered() {
        let mut worker = Latest::new(|value: u32, _| Ok(value));
        worker.request(1);
        worker.request(2);
        worker.request(3);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = worker.poll() {
                assert_eq!(result.unwrap(), 3);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(worker.poll().is_none());
    }
    #[test]
    fn reports_panics_as_errors() {
        let mut worker = Latest::new(|_: (), _| -> Result<(), String> { panic!("fixture") });
        worker.request(());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = worker.poll() {
                assert!(result.is_err());
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }
}
