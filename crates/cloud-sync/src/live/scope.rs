use std::future::Future;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

#[derive(Clone)]
pub struct TaskScope {
    token: CancellationToken,
    tracker: TaskTracker,
    runtime: Option<Handle>,
}

impl Default for TaskScope {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskScope {
    pub fn new() -> Self {
        Self { token: CancellationToken::new(), tracker: TaskTracker::new(), runtime: Handle::try_current().ok() }
    }

    pub fn is_closed(&self) -> bool {
        self.token.is_cancelled()
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let _ = self.spawn_value(future);
    }

    pub fn spawn_value<F, T>(&self, future: F) -> Option<JoinHandle<Option<T>>>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        if self.token.is_cancelled() {
            return None;
        }
        let runtime = Handle::try_current().ok().or_else(|| self.runtime.clone())?;
        let token = self.token.clone();
        let task = async move {
            tokio::select! {
                biased;
                () = token.cancelled() => None,
                value = future => Some(value),
            }
        };
        Some(self.tracker.spawn_on(task, &runtime))
    }

    pub async fn close(&self) {
        self.token.cancel();
        self.tracker.close();
        self.tracker.wait().await;
    }
}

pub async fn within<F: Future>(limit: Duration, future: F) -> Option<F::Output> {
    tokio::time::timeout(limit, future).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_task_starts_from_a_thread_without_a_runtime() {
        let scope = TaskScope::new();
        let task = std::thread::scope(|threads| threads.spawn(|| scope.spawn_value(async { 7 })).join().unwrap());
        assert_eq!(task.expect("a task").await.unwrap(), Some(7));
        scope.close().await;
        assert!(scope.spawn_value(async { 8 }).is_none());
    }
}
