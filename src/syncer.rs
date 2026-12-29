//! The sync folder: a thread that runs the Drive core's sync engine on ~/VaultSpec Drive (or the folder chosen in
//! Preferences) against My files. A pass runs at start, every 30 seconds, soon after something changes in the folder
//! (watched cheaply by its size and times), and whenever the window asks. Each pass reports back to the window and
//! the tray.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use drive_core::sync::{Progress, Sync};

/// What the window and tray show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Syncing { file: Option<String>, done: u64, total: u64 },
    UpToDate { at: SystemTime, problems: Vec<String> },
    Offline,
    SignedOut,
    Failed(String),
}

impl Status {
    pub fn text(&self) -> String {
        match self {
            Status::Starting => "Starting sync…".into(),
            Status::Syncing { file: Some(f), done, total } if *total > 0 => {
                format!("Syncing {} ({}%)", f.rsplit('/').next().unwrap_or(f), done * 100 / total)
            }
            Status::Syncing { .. } => "Syncing…".into(),
            Status::UpToDate { problems, .. } if !problems.is_empty() => {
                if problems.len() == 1 { "Up to date, 1 file couldn't sync".into() } else { format!("Up to date, {} files couldn't sync", problems.len()) }
            }
            Status::UpToDate { .. } => "Up to date".into(),
            Status::Offline => "Waiting for a connection".into(),
            Status::SignedOut => "Signed out".into(),
            Status::Failed(why) => format!("Sync stopped: {why}"),
        }
    }
}

enum Ask {
    Now,
    Stop,
}

/// The running sync. Dropping it stops the thread after the pass it's in.
pub struct Syncer {
    ask: Sender<Ask>,
    pub folder: PathBuf,
}

impl Syncer {
    pub fn now(&self) {
        let _ = self.ask.send(Ask::Now);
    }
}

impl Drop for Syncer {
    fn drop(&mut self) {
        let _ = self.ask.send(Ask::Stop);
    }
}

struct Report<'a>(&'a async_channel::Sender<Status>, Instant);

impl Progress for Report<'_> {
    fn file(&mut self, path: &str, done: u64, total: u64) {
        // At most a few updates a second
        if self.1.elapsed() > Duration::from_millis(250) || done == total {
            self.1 = Instant::now();
            let _ = self.0.send_blocking(Status::Syncing { file: Some(path.into()), done, total });
        }
    }
}

/// A cheap fingerprint of the folder: every path with its size and time. When it changes, something was saved.
fn fingerprint(root: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0;
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for e in read.flatten() {
            seen += 1;
            if seen > 200_000 {
                return h.finish();
            }
            let Ok(m) = e.metadata() else { continue };
            e.path().hash(&mut h);
            m.len().hash(&mut h);
            m.modified().ok().hash(&mut h);
            if m.is_dir() {
                stack.push(e.path());
            }
        }
    }
    h.finish()
}

/// Starts syncing `folder` with My files. Status updates arrive on the returned receiver.
pub fn start(drive: Arc<drive_core::drive::Drive>, remote_root: String, folder: PathBuf) -> (Syncer, async_channel::Receiver<Status>) {
    let (ask, asked) = mpsc::channel::<Ask>();
    let (tell, told) = async_channel::unbounded::<Status>();
    let local = folder.clone();
    std::thread::Builder::new()
        .name("sync".into())
        .spawn(move || {
            let _ = std::fs::create_dir_all(crate::store::data_dir());
            let device = gtk::glib::host_name().to_string();
            let sync = match Sync::open(drive, &local, &remote_root, &crate::store::sync_state(), &device) {
                Ok(s) => s,
                Err(e) => {
                    let _ = tell.send_blocking(Status::Failed(e.to_string()));
                    return;
                }
            };
            let mut last_seen = 0u64;
            let mut wait = Duration::ZERO;
            loop {
                // Wait for the next pass: the timer, a request, or a change in the folder
                let started = Instant::now();
                while started.elapsed() < wait {
                    match asked.recv_timeout(Duration::from_secs(2).min(wait.saturating_sub(started.elapsed())).max(Duration::from_millis(10))) {
                        Ok(Ask::Now) => break,
                        Ok(Ask::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) => {
                            if fingerprint(&local) != last_seen {
                                // Let a save finish before reading it
                                std::thread::sleep(Duration::from_secs(2));
                                break;
                            }
                        }
                    }
                }
                let _ = tell.send_blocking(Status::Syncing { file: None, done: 0, total: 0 });
                let outcome = sync.run(&mut Report(&tell, Instant::now()));
                last_seen = fingerprint(&local);
                let status = match outcome {
                    Ok(report) => Status::UpToDate { at: SystemTime::now(), problems: report.errors },
                    Err(drive_core::Error::Network(_)) => Status::Offline,
                    Err(drive_core::Error::Http { status: 401, .. }) => Status::SignedOut,
                    Err(e) => Status::Failed(e.to_string()),
                };
                wait = match status {
                    Status::SignedOut => {
                        let _ = tell.send_blocking(status);
                        return;
                    }
                    Status::Offline | Status::Failed(_) => Duration::from_secs(60),
                    _ => Duration::from_secs(30),
                };
                if tell.send_blocking(status).is_err() {
                    return;
                }
            }
        })
        .expect("sync thread");
    (Syncer { ask, folder }, told)
}
