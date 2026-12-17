//! OpenSSH-backed SSH provider.
//!
//! M1 runs the system OpenSSH client inside a PTY using a structured argv
//! array built by [`crate::security::build_ssh_argv`]. This deliberately
//! inherits the user's existing `~/.ssh/config`, `known_hosts`, agent keys and
//! `ProxyJump` behaviour, and never disables host-key verification
//! (PRD FR-01 / section 7.2).

use std::path::PathBuf;

use portable_pty::CommandBuilder;

use super::{ConnectionProvider, PtySession};
use crate::domain::{SshSpec, TerminalDimensions};
use crate::error::AppResult;
use crate::security::build_ssh_argv;

/// Spawn an OpenSSH client connected to `spec` under a PTY sized to `dims`.
pub fn spawn_openssh(
    spec: &SshSpec,
    dims: TerminalDimensions,
) -> AppResult<Box<dyn ConnectionProvider>> {
    spawn_openssh_with_approval(spec, dims, None)
}

/// Spawn an OpenSSH client with an optional one-shot user-approved `SHA256:...`
/// host-key fingerprint (verified cryptographically by OpenSSH on prompt).
pub fn spawn_openssh_with_approval(
    spec: &SshSpec,
    dims: TerminalDimensions,
    approved_fingerprint: Option<&str>,
) -> AppResult<Box<dyn ConnectionProvider>> {
    let argv = build_ssh_argv(spec)?;
    let mut cmd = CommandBuilder::new(&argv[0]);
    for arg in &argv[1..] {
        cmd.arg(arg);
    }

    cmd.env("TERM", sanitize_term(spec.term.as_deref()));
    cmd.env(
        "LANG",
        std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".into()),
    );
    if let Some(home) = crate::platform::home_dir() {
        cmd.cwd(home);
    }

    // Optional automatic login password from the credential inventory (and/or
    // one-shot user-approved SHA256 host-key fingerprint when password auth is active).
    let has_password = spec.password.as_deref().is_some_and(|p| !p.is_empty());
    let valid_fp = approved_fingerprint.and_then(crate::askpass::validate_sha256_fingerprint);
    let mut askpass_dir: Option<PathBuf> = None;
    if has_password {
        let dir = crate::askpass::create_askpass_with_approval(spec.password.as_deref(), valid_fp)?;
        #[cfg(unix)]
        let script = dir.join("askpass.sh");
        #[cfg(not(unix))]
        let script = dir.join("askpass.cmd");
        cmd.env("SSH_ASKPASS", script.to_string_lossy().to_string());
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        #[cfg(unix)]
        cmd.env(
            "DISPLAY",
            std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()),
        );
        askpass_dir = Some(dir);
    }

    let session = PtySession::spawn(cmd, dims)?;
    if let Some(dir) = askpass_dir {
        // Safety net: if the session is never explicitly closed, drop the helper
        // after two minutes (authentication is long over by then).
        let cleanup = dir.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(120));
            let _ = std::fs::remove_dir_all(cleanup);
        });
        session.set_cleanup(dir);
    }
    Ok(Box::new(session))
}

/// Constrain the requested `TERM` to a safe character set. Anything unexpected
/// falls back to `xterm-256color`.
fn sanitize_term(term: Option<&str>) -> String {
    match term {
        Some(t)
            if !t.is_empty()
                && t.len() <= 64
                && t.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')) =>
        {
            t.to_string()
        }
        _ => "xterm-256color".to_string(),
    }
}
