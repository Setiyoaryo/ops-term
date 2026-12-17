//! Asynchronous SFTP directory operations, multi-file Transfer Queue (supporting
//! OS file drag-and-drop with live byte/speed progress), and Quick Remote File Editor.

use crate::background::Task;
use crate::ui_kit::human_bytes;
use opsterm_core::{
    domain::SshSpec,
    sftp::{self, SftpEntry},
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

pub const QUICK_EDIT_MAX_BYTES: usize = 512 * 1024;

pub enum Action {
    List,
    Mkdir(String),
    Remove(String, bool),
    Rename { from: String, to: String },
}

pub struct Request {
    pub device_id: String,
    pub path: String,
    pub action: Action,
}

pub struct Pending {
    pub device_id: String,
    pub path: String,
    pub task: Task<Result<Vec<SftpEntry>, String>>,
}

fn hydrate_spec_secret(
    mut spec: SshSpec,
    credential_ref: Option<String>,
    secret: Option<String>,
) -> SshSpec {
    let resolved = secret.or_else(|| {
        credential_ref
            .as_deref()
            .and_then(|r| opsterm_core::credential::resolve(r).ok())
    });
    if let Some(secret) = resolved {
        spec.password = Some(secret);
    }
    spec
}

impl Pending {
    pub fn start(
        spec: SshSpec,
        request: Request,
        credential_ref: Option<String>,
        secret: Option<String>,
    ) -> Result<Self, String> {
        let path = request.path.clone();
        let task = Task::spawn(move || {
            let spec = hydrate_spec_secret(spec, credential_ref, secret);
            let result = match request.action {
                Action::List => Ok(()),
                Action::Mkdir(target) => sftp::mkdir(&spec, &target),
                Action::Remove(target, is_dir) => sftp::remove(&spec, &target, is_dir),
                Action::Rename { from, to } => sftp::rename(&spec, &from, &to),
            };
            result
                .and_then(|()| sftp::list(&spec, &path))
                .map_err(|e| e.to_string())
        })?;
        Ok(Self {
            device_id: request.device_id,
            path: request.path,
            task,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
}

impl TransferDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Upload => "UP",
            Self::Download => "DOWN",
        }
    }
}

#[derive(Clone, Debug)]
pub enum TransferState {
    Queued,
    Running { started_at: Instant },
    Done { duration_ms: u64, bytes: u64 },
    Failed(String),
}

pub struct QueuedTransferSpec {
    pub spec: SshSpec,
    pub credential_ref: Option<String>,
    pub secret: Option<String>,
}

pub struct TransferJob {
    pub id: u64,
    pub device_id: String,
    pub device_name: String,
    pub direction: TransferDirection,
    pub file_name: String,
    pub local_path: String,
    pub remote_path: String,
    pub expected_bytes: u64,
    pub state: TransferState,
    pub auth: Option<QueuedTransferSpec>,
}

impl TransferJob {
    /// Sample current bytes transferred (live local file growth for downloads,
    /// full source size once running for uploads) and compute speed summary.
    pub fn progress_summary(&self) -> (f32, String) {
        match &self.state {
            TransferState::Queued => (0.0, "Queued".into()),
            TransferState::Running { started_at } => {
                let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
                let current_bytes = match self.direction {
                    TransferDirection::Download => std::fs::metadata(&self.local_path)
                        .map(|m| m.len())
                        .unwrap_or(0),
                    TransferDirection::Upload => 0,
                };
                if self.expected_bytes > 0 && current_bytes > 0 {
                    let frac =
                        (current_bytes as f32 / self.expected_bytes as f32).clamp(0.02, 0.99);
                    let bps = (current_bytes as f64 / elapsed) as u64;
                    (
                        frac,
                        format!(
                            "{} / {} ({}/s)",
                            human_bytes(current_bytes),
                            human_bytes(self.expected_bytes),
                            human_bytes(bps)
                        ),
                    )
                } else if self.expected_bytes > 0 {
                    (
                        0.35,
                        format!(
                            "Transferring {} ({:.1}s)",
                            human_bytes(self.expected_bytes),
                            elapsed
                        ),
                    )
                } else {
                    (0.35, format!("Transferring ({:.1}s)", elapsed))
                }
            }
            TransferState::Done { duration_ms, bytes } => {
                let secs = (*duration_ms as f64 / 1000.0).max(0.001);
                let bps = (*bytes as f64 / secs) as u64;
                (
                    1.0,
                    format!(
                        "Done · {} in {}ms ({}/s)",
                        human_bytes(*bytes),
                        duration_ms,
                        human_bytes(bps)
                    ),
                )
            }
            TransferState::Failed(err) => (0.0, format!("Failed: {err}")),
        }
    }
}

pub struct TransferQueue {
    pub next_id: u64,
    pub jobs: VecDeque<TransferJob>,
    pub active_task: Option<(u64, Task<Result<u64, String>>)>,
    pub download_dir: String,
}

impl Default for TransferQueue {
    fn default() -> Self {
        let default_dir = opsterm_core::platform::home_dir()
            .map(|h| h.join("Downloads"))
            .filter(|d| d.is_dir())
            .unwrap_or_else(std::env::temp_dir)
            .to_string_lossy()
            .into_owned();
        Self {
            next_id: 1,
            jobs: VecDeque::new(),
            active_task: None,
            download_dir: default_dir,
        }
    }
}

impl TransferQueue {
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        &mut self,
        device_id: String,
        device_name: String,
        direction: TransferDirection,
        local_path: String,
        remote_path: String,
        expected_bytes: u64,
        auth: QueuedTransferSpec,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        let file_name = remote_path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&remote_path)
            .to_string();
        self.jobs.push_back(TransferJob {
            id,
            device_id,
            device_name,
            direction,
            file_name,
            local_path,
            remote_path,
            expected_bytes,
            state: TransferState::Queued,
            auth: Some(auth),
        });
        while self.jobs.len() > 32 {
            if self.jobs.front().is_some_and(|j| {
                matches!(
                    j.state,
                    TransferState::Done { .. } | TransferState::Failed(_)
                )
            }) {
                self.jobs.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn clear_finished(&mut self) {
        self.jobs.retain(|j| {
            !matches!(
                j.state,
                TransferState::Done { .. } | TransferState::Failed(_)
            )
        });
    }

    /// Poll active transfer and start the next queued job. Returns `Some(device_id)` when an
    /// upload finishes so the caller can refresh the current remote directory listing.
    pub fn poll(&mut self, ctx: &eframe::egui::Context) -> Option<String> {
        let mut completed_upload_device = None;
        if let Some((job_id, task)) = self.active_task.take() {
            task.bind(ctx);
            match task.poll() {
                Ok(None) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                    self.active_task = Some((job_id, task));
                    return None;
                }
                Ok(Some(outcome)) => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        let duration_ms = match &job.state {
                            TransferState::Running { started_at } => {
                                started_at.elapsed().as_millis() as u64
                            }
                            _ => 1,
                        };
                        match outcome {
                            Ok(bytes) => {
                                if job.direction == TransferDirection::Upload {
                                    completed_upload_device = Some(job.device_id.clone());
                                }
                                job.state = TransferState::Done { duration_ms, bytes };
                            }
                            Err(err) => {
                                job.state = TransferState::Failed(err);
                            }
                        }
                    }
                }
                Err(err) => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.state = TransferState::Failed(err);
                    }
                }
            }
        }

        if self.active_task.is_none() {
            if let Some(next) = self
                .jobs
                .iter_mut()
                .find(|j| matches!(j.state, TransferState::Queued))
            {
                if let Some(auth) = next.auth.take() {
                    let job_id = next.id;
                    let dir = next.direction;
                    let local = next.local_path.clone();
                    let remote = next.remote_path.clone();
                    let expected = next.expected_bytes;
                    next.state = TransferState::Running {
                        started_at: Instant::now(),
                    };
                    match Task::spawn(move || {
                        let spec = hydrate_spec_secret(auth.spec, auth.credential_ref, auth.secret);
                        match dir {
                            TransferDirection::Upload => {
                                let size = std::fs::metadata(&local)
                                    .map(|m| m.len())
                                    .unwrap_or(expected);
                                sftp::upload(&spec, &local, &remote).map_err(|e| e.to_string())?;
                                Ok(size)
                            }
                            TransferDirection::Download => {
                                if let Some(parent) = PathBuf::from(&local).parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                sftp::download(&spec, &remote, &local)
                                    .map_err(|e| e.to_string())?;
                                let size = std::fs::metadata(&local)
                                    .map(|m| m.len())
                                    .unwrap_or(expected);
                                Ok(size)
                            }
                        }
                    }) {
                        Ok(task) => {
                            task.bind(ctx);
                            self.active_task = Some((job_id, task));
                        }
                        Err(e) => {
                            next.state = TransferState::Failed(e);
                        }
                    }
                }
            }
        }
        completed_upload_device
    }
}

pub struct RemoteFileEditor {
    pub device_name: String,
    pub remote_path: String,
    pub content: String,
    pub dirty: bool,
    pub loading: Option<Task<Result<String, String>>>,
    pub saving: Option<Task<Result<(), String>>>,
    pub status: String,
    pub error: Option<String>,
    pub auth_spec: SshSpec,
    pub credential_ref: Option<String>,
    pub secret: Option<String>,
}

impl RemoteFileEditor {
    pub fn open_remote(
        device_name: String,
        remote_path: String,
        spec: SshSpec,
        credential_ref: Option<String>,
        secret: Option<String>,
    ) -> Result<Self, String> {
        let s = spec.clone();
        let c = credential_ref.clone();
        let sec = secret.clone();
        let rp = remote_path.clone();
        let loading = Task::spawn(move || {
            let hydrated = hydrate_spec_secret(s, c, sec);
            sftp::read_text_limited(&hydrated, &rp, QUICK_EDIT_MAX_BYTES).map_err(|e| e.to_string())
        })?;
        Ok(Self {
            device_name,
            remote_path,
            content: String::new(),
            dirty: false,
            loading: Some(loading),
            saving: None,
            status: "Downloading remote file…".into(),
            error: None,
            auth_spec: spec,
            credential_ref,
            secret,
        })
    }

    pub fn save_remote(&mut self) {
        if self.saving.is_some() || self.loading.is_some() {
            return;
        }
        let s = self.auth_spec.clone();
        let c = self.credential_ref.clone();
        let sec = self.secret.clone();
        let rp = self.remote_path.clone();
        let body = self.content.clone();
        match Task::spawn(move || {
            let hydrated = hydrate_spec_secret(s, c, sec);
            sftp::write_text_atomic(&hydrated, &rp, &body).map_err(|e| e.to_string())
        }) {
            Ok(task) => {
                self.saving = Some(task);
                self.status = "Uploading changes…".into();
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Returns `true` when a save just succeeded so SFTP Browser can refresh directory size/mtime.
    pub fn poll(&mut self, ctx: &eframe::egui::Context) -> bool {
        let mut saved_ok = false;
        if let Some(task) = self.loading.take() {
            task.bind(ctx);
            match task.poll() {
                Ok(None) => self.loading = Some(task),
                Ok(Some(Ok(text))) => {
                    let lines = text.lines().count();
                    let bytes = text.len();
                    self.content = text;
                    self.dirty = false;
                    self.status = format!("Loaded {lines} line(s) ({})", human_bytes(bytes as u64));
                    self.error = None;
                }
                Ok(Some(Err(err))) | Err(err) => {
                    self.error = Some(err);
                    self.status.clear();
                }
            }
        }
        if let Some(task) = self.saving.take() {
            task.bind(ctx);
            match task.poll() {
                Ok(None) => self.saving = Some(task),
                Ok(Some(Ok(()))) => {
                    self.dirty = false;
                    self.status = "Saved & uploaded to remote host.".into();
                    self.error = None;
                    saved_ok = true;
                }
                Ok(Some(Err(err))) | Err(err) => {
                    self.error = Some(err);
                    self.status.clear();
                }
            }
        }
        saved_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_queue_tracks_queued_items_and_clears_finished() {
        let mut q = TransferQueue::default();
        let spec = SshSpec {
            host: "10.0.0.1".into(),
            port: 22,
            username: Some("root".into()),
            identity_file: None,
            proxy_jump: None,
            name: None,
            term: None,
            connect_timeout: Some(5),
            server_alive_interval: None,
            x11_forwarding: false,
            forward_agent: false,
            compression: false,
            certificate_file: None,
            pkcs11_provider: None,
            engine: None,
            legacy_crypto: false,
            password: None,
        };
        q.enqueue(
            "dev1".into(),
            "BR-APJII".into(),
            TransferDirection::Upload,
            "/tmp/a.cfg".into(),
            "/etc/a.cfg".into(),
            2048,
            QueuedTransferSpec {
                spec,
                credential_ref: None,
                secret: None,
            },
        );
        assert_eq!(q.jobs.len(), 1);
        q.jobs[0].state = TransferState::Done {
            duration_ms: 120,
            bytes: 2048,
        };
        let (frac, summary) = q.jobs[0].progress_summary();
        assert_eq!(frac, 1.0);
        assert!(summary.contains("Done"));
        q.clear_finished();
        assert!(q.jobs.is_empty());
    }
}
