//! Background ordered persistence for settings and recent items.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use rain_core::AppSettings;
use rain_core::config::{begin_pending_save, finish_pending_save};

use crate::recent;

enum Job {
    Settings {
        path: PathBuf,
        settings: AppSettings,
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
}

impl Persistence {
    /// Starts the background writer thread.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let join = thread::Builder::new()
            .name("rain-persistence".to_owned())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Settings { path, settings } => {
                            let _ = settings.save(&path);
                            finish_pending_save(&path);
                        }
                        Job::Recent {
                            settings_path,
                            items,
                        } => {
                            let recent_path = recent::recent_store_path(&settings_path);
                            recent::save_recent(&settings_path, &items);
                            finish_pending_save(&recent_path);
                        }
                        Job::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            })
            .ok();
        Self { tx: Some(tx), join }
    }

    /// Queues a settings write without blocking the UI thread.
    pub fn save_settings(&self, path: &Path, settings: &AppSettings) {
        begin_pending_save(path);
        let sent = self.tx.as_ref().is_some_and(|tx| {
            tx.send(Job::Settings {
                path: path.to_path_buf(),
                settings: settings.clone(),
            })
            .is_ok()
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
            tx.send(Job::Recent {
                settings_path: settings_path.to_path_buf(),
                items: items.to_vec(),
            })
            .is_ok()
        });
        if !sent {
            finish_pending_save(&recent_path);
        }
    }

    /// Waits until every write queued before this call has reached disk.
    pub fn flush(&self) {
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx.send(Job::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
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
