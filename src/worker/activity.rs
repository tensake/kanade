use std::sync::{Arc, Mutex};

use serde::Serialize;

#[derive(Clone, Serialize)]
pub(crate) struct TaskStatus {
    pub id: String,
    pub kind: &'static str,
    pub title: String,
    pub href: String,
    pub status: &'static str,
    pub done: usize,
    pub total: usize,
    pub fraction: Option<f64>,
    pub detail: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct WatchActivity(Arc<Mutex<Option<TaskStatus>>>);

impl WatchActivity {
    pub fn current(&self) -> Option<TaskStatus> {
        self.0.lock().expect("watch activity").clone()
    }

    pub(super) fn start(&self, id: i64, name: String, status: &'static str) -> WatchTask {
        *self.0.lock().expect("watch activity") = Some(TaskStatus {
            id: format!("watch:{id}"),
            kind: "watcher",
            title: format!("Watcher · {name}"),
            href: format!("/watches/{id}"),
            status,
            done: 0,
            total: 0,
            fraction: None,
            detail: None,
        });
        WatchTask(self.clone())
    }
}

pub(super) struct WatchTask(WatchActivity);

impl WatchTask {
    pub fn fraction(&self, progress: f64) {
        if let Some(task) = self.0.0.lock().expect("watch activity").as_mut() {
            task.fraction = Some(progress);
        }
    }
    pub fn update(&self, status: &'static str, done: usize, total: usize, detail: Option<String>) {
        if let Some(task) = self.0.0.lock().expect("watch activity").as_mut() {
            task.status = status;
            task.done = done;
            task.total = total;
            task.fraction = None;
            task.detail = detail;
        }
    }
}

impl Drop for WatchTask {
    fn drop(&mut self) {
        *self.0.0.lock().expect("watch activity") = None;
    }
}
