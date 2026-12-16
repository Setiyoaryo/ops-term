//! Capture the device and directory for each asynchronous SFTP operation.

use crate::background::Task;
use opsterm_core::{
    domain::SshSpec,
    security,
    sftp::{self, SftpEntry},
};
use std::process::Command;

pub enum Action {
    List,
    Mkdir(String),
    Remove(String, bool),
    Rename { from: String, to: String },
    Upload { local: String, remote: String },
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

impl Pending {
    pub fn start(
        mut spec: SshSpec,
        request: Request,
        credential_ref: Option<String>,
        secret: Option<String>,
    ) -> Result<Self, String> {
        let path = request.path.clone();
        let task = Task::spawn(move || {
            let secret = secret.or_else(|| {
                credential_ref
                    .as_deref()
                    .and_then(|r| opsterm_core::credential::resolve(r).ok())
            });
            if let Some(secret) = secret {
                spec.password = Some(secret);
            }
            let result = match request.action {
                Action::List => Ok(()),
                Action::Mkdir(target) => sftp::mkdir(&spec, &target),
                Action::Remove(target, is_dir) => sftp::remove(&spec, &target, is_dir),
                Action::Rename { from, to } => sftp::rename(&spec, &from, &to),
                Action::Upload { local, remote } => (|| {
                    let dest = security::ssh_destination(&spec)?;
                    let target = format!("{dest}:{remote}");
                    let argv = security::build_scp_argv(&spec, false, &[local, target])?;
                    let mut cmd = Command::new(&argv[0]);
                    cmd.args(&argv[1..]);
                    let askpass_dir =
                        opsterm_core::askpass::apply_askpass(&mut cmd, spec.password.as_deref());
                    let output = cmd.output();
                    if let Some(dir) = askpass_dir {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                    let output = output.map_err(opsterm_core::error::AppError::Io)?;
                    if !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let detail = stderr.lines().last().unwrap_or("scp upload failed");
                        Err(opsterm_core::error::AppError::Validation(
                            detail.trim().to_string(),
                        ))
                    } else {
                        Ok(())
                    }
                })(),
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
