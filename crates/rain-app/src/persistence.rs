//! Background ordered persistence for settings and recent items.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use rain_core::AppSettings;
use rain_core::config::{begin_pending_save, finish_pending_save};

use crate::recent;

enum Job {
    Settings {
        path: PathBuf,
        settings: Box<AppSettings>,
    },
    Recent {
        settings_path: PathBuf,
        items: Vec<String>,
    },
    Flush(Sender<()>),
}

/// Writes settings and recents on a dedicated thread in request order.
pub struct Persistence {
    tx: Option<Sender<Job>>,
    join: Option<JoinHandle<()>>,
    pending: Arc<AtomicUsize>,
}

impl Persistence {
    /// Starts the background writer thread.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let pending = Arc::new(AtomicUsize::new(0));
        let pending_worker = Arc::clone(&pending);
        let join = thread::Builder::new()
            .name("rain-persistence".to_owned())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Settings { path, settings } => {
                            let _ = settings.save(&path);
                            finish_pending_save(&path);
                            pending_worker.fetch_sub(1, Ordering::SeqCst);
                        }
                        Job::Recent {
                            settings_path,
                            items,
                        } => {
                            let recent_path = recent::recent_store_path(&settings_path);
                            recent::save_recent(&settings_path, &items);
                            finish_pending_save(&recent_path);
                            pending_worker.fetch_sub(1, Ordering::SeqCst);
                        }
                        Job::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            })
            .ok();
        Self {
            tx: Some(tx),
            join,
            pending,
        }
    }

    /// Queues a settings write without blocking the UI thread.
    pub fn save_settings(&self, path: &Path, settings: &AppSettings) {
        begin_pending_save(path);
        let sent = self.tx.as_ref().is_some_and(|tx| {
            if tx
                .send(Job::Settings {
                    path: path.to_path_buf(),
                    settings: Box::new(settings.clone()),
                })
                .is_ok()
            {
                self.pending.fetch_add(1, Ordering::SeqCst);
                true
            } else {
                false
            }
        });
        if !sent {
            finish_pending_save(path);
        }
    }

    /// Queues a recents write without blocking the UI thread.
    pub fn save_recent(&self, settings_path: &Path, items: &[String]) {
        let recent_path = recent::recent_store_path(settings_path);
        begin_pending_save(&recent_path);
        let sent = self.tx.as_ref().is_some_and(|tx| {
            if tx
                .send(Job::Recent {
                    settings_path: settings_path.to_path_buf(),
                    items: items.to_vec(),
                })
                .is_ok()
            {
                self.pending.fetch_add(1, Ordering::SeqCst);
                true
            } else {
                false
            }
        });
        if !sent {
            finish_pending_save(&recent_path);
        }
    }

    /// Whether every queued write has finished.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.pending.load(Ordering::SeqCst) == 0
    }

    /// Returns a receiver that fires once every write queued before it has reached disk.
    #[must_use]
    pub fn flush_receiver(&self) -> Receiver<()> {
        let (ack_tx, ack_rx) = mpsc::channel();
        if let Some(tx) = self.tx.as_ref() {
            let _ = tx.send(Job::Flush(ack_tx));
        }
        ack_rx
    }

    /// Waits until every write queued before this call has reached disk.
    pub fn flush(&self) {
        let _ = self.flush_receiver().recv();
    }
}

impl Default for Persistence {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Persistence {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
