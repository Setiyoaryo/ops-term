//! Shared SSH_ASKPASS helper used to feed inventory passwords and user-approved
//! exact `SHA256:...` host-key fingerprints to OpenSSH clients (ssh, sftp, scp)
//! without ever putting a secret on the command line or weakening host-key checks.
//!
//! By default (`approved_fingerprint = None`), any host-key confirmation prompt
//! is recorded to `hostkey_prompt` (`0600`) for UI inspection and rejected with
//! `exit 1` so an unknown host is never auto-trusted. Only when the user
//! explicitly approves a specific `SHA256:...` fingerprint in the UI does a
//! single reconnect pass that exact fingerprint back to OpenSSH (which OpenSSH
//! cryptographically verifies before writing `~/.ssh/known_hosts`).

use std::path::{Path, PathBuf};

use crate::error::AppResult;

/// Validate an OpenSSH SHA-256 fingerprint token (`SHA256:<base64>`) so it can
/// be safely written to a private `0600` approval file without shell metacharacters.
pub fn validate_sha256_fingerprint(fp: &str) -> Option<&str> {
    let trimmed = fp.trim();
    let rest = trimmed.strip_prefix("SHA256:")?;
    if rest.len() < 16 || rest.len() > 96 {
        return None;
    }
    if rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
    {
        Some(trimmed)
    } else {
        None
    }
}

/// Create a private askpass helper directory for a password only (no host-key approval).
pub fn create_askpass(password: &str) -> AppResult<PathBuf> {
    create_askpass_with_approval(Some(password), None)
}

/// Create a private askpass helper directory with optional password and optional
/// one-shot user-approved `SHA256:...` host-key fingerprint.
#[cfg(unix)]
pub fn create_askpass_with_approval(
    password: Option<&str>,
    approved_fingerprint: Option<&str>,
) -> AppResult<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let dir = std::env::temp_dir().join(format!("opsterm-askpass-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;

    let capture_path = dir.join("hostkey_prompt");
    let pass_clause = if let Some(pw) = password.filter(|p| !p.is_empty()) {
        let pass_path = dir.join("pass");
        let mut pass = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&pass_path)?;
        pass.write_all(pw.as_bytes())?;
        pass.flush()?;
        format!("exec cat '{}'", pass_path.display())
    } else {
        "exit 1".to_string()
    };

    let hostkey_clause =
        if let Some(fp) = approved_fingerprint.and_then(validate_sha256_fingerprint) {
            let fp_path = dir.join("approved_fp");
            let mut fp_file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&fp_path)?;
            fp_file.write_all(fp.as_bytes())?;
            fp_file.flush()?;
            format!(
                "printf '%s' \"$1\" > '{}' 2>/dev/null; exec cat '{}'",
                capture_path.display(),
                fp_path.display()
            )
        } else {
            format!(
                "printf '%s' \"$1\" > '{}' 2>/dev/null; exit 1",
                capture_path.display()
            )
        };

    let script_path = dir.join("askpass.sh");
    let mut script = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&script_path)?;
    script.write_all(
        format!(
            "#!/bin/sh\numask 077\ncase \"$1\" in\n  *continue\\ connecting*|*authenticity\\ of\\ host*) {hostkey_clause} ;;\n  *assword*|*assphrase*) {pass_clause} ;;\n  *) exit 1 ;;\nesac\n"
        )
        .as_bytes(),
    )?;
    script.flush()?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Create an askpass helper for Windows OpenSSH.
#[cfg(not(unix))]
pub fn create_askpass_with_approval(
    password: Option<&str>,
    approved_fingerprint: Option<&str>,
) -> AppResult<PathBuf> {
    use std::io::Write;

    let dir = std::env::temp_dir().join(format!("opsterm-askpass-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;

    let capture_path = dir.join("hostkey_prompt");
    let mut body = String::from("@echo off\r\n");

    if let Some(fp) = approved_fingerprint.and_then(validate_sha256_fingerprint) {
        let fp_path = dir.join("approved_fp");
        let mut fp_file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&fp_path)?;
        fp_file.write_all(fp.as_bytes())?;
        fp_file.flush()?;
        body.push_str(&format!(
            "echo %~1 | findstr /I \"continue connecting\" >nul\r\nif not errorlevel 1 (\r\n  >\"{}\" echo %~1\r\n  type \"{}\"\r\n  exit /b 0\r\n)\r\n",
            capture_path.display(),
            fp_path.display()
        ));
    } else {
        body.push_str(&format!(
            "echo %~1 | findstr /I \"continue connecting\" >nul\r\nif not errorlevel 1 (\r\n  >\"{}\" echo %~1\r\n  exit /b 1\r\n)\r\n",
            capture_path.display()
        ));
    }

    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        let pass_path = dir.join("pass");
        let mut pass = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&pass_path)?;
        pass.write_all(pw.as_bytes())?;
        pass.flush()?;
        body.push_str(&format!(
            "echo %~1 | findstr /I \"assword assphrase\" >nul\r\nif errorlevel 1 exit /b 1\r\ntype \"{}\"\r\n",
            pass_path.display()
        ));
    } else {
        body.push_str("exit /b 1\r\n");
    }

    let script_path = dir.join("askpass.cmd");
    let mut script = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&script_path)?;
    script.write_all(body.as_bytes())?;
    script.flush()?;
    Ok(dir)
}

/// Read any host-key prompt captured by `askpass` before rejecting an unknown host.
pub fn read_captured_hostkey_prompt(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("hostkey_prompt"))
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// Apply the askpass environment to a command when a password is present.
pub fn apply_askpass(
    command: &mut std::process::Command,
    password: Option<&str>,
) -> Option<PathBuf> {
    let password = password.filter(|p| !p.is_empty())?;
    let dir = create_askpass(password).ok()?;
    #[cfg(unix)]
    let script = dir.join("askpass.sh");
    #[cfg(not(unix))]
    let script = dir.join("askpass.cmd");
    command.env("SSH_ASKPASS", script);
    command.env("SSH_ASKPASS_REQUIRE", "force");
    #[cfg(unix)]
    command.env(
        "DISPLAY",
        std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()),
    );
    Some(dir)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn askpass_files_are_private_and_correct() {
        let dir = create_askpass("hunter2").expect("askpass");
        let pass = dir.join("pass");
        let script = dir.join("askpass.sh");
        assert_eq!(
            std::fs::metadata(&pass).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(std::fs::read_to_string(&pass).unwrap(), "hunter2");
        assert!(std::fs::read_to_string(&script).unwrap().contains("cat"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn askpass_answers_password_prompts_only() {
        let dir = create_askpass("hunter2").expect("askpass");
        let script = dir.join("askpass.sh");

        let password = std::process::Command::new(&script)
            .arg("root@example.com's password: ")
            .output()
            .expect("run askpass");
        assert!(password.status.success());
        assert_eq!(password.stdout, b"hunter2");

        // Forced askpass must not answer a host-key confirmation with the
        // password; it records the prompt for UI inspection and exits 1.
        let prompt_txt =
            "The authenticity of host '10.0.0.1' can't be established.\nED25519 key fingerprint is SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";
        let host_key = std::process::Command::new(&script)
            .arg(prompt_txt)
            .output()
            .expect("run askpass");
        assert!(!host_key.status.success());
        assert!(host_key.stdout.is_empty());
        assert!(read_captured_hostkey_prompt(&dir)
            .unwrap()
            .contains("SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn askpass_with_explicit_fingerprint_approval_echoes_exact_sha256() {
        let fp = "SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU";
        let dir = create_askpass_with_approval(Some("secret"), Some(fp)).unwrap();
        let script = dir.join("askpass.sh");

        let hk = std::process::Command::new(&script)
            .arg("Are you sure you want to continue connecting (yes/no/[fingerprint])? ")
            .output()
            .unwrap();
        assert!(hk.status.success());
        assert_eq!(hk.stdout, fp.as_bytes());

        let pw = std::process::Command::new(&script)
            .arg("Password: ")
            .output()
            .unwrap();
        assert!(pw.status.success());
        assert_eq!(pw.stdout, b"secret");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
