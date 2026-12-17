//! SSH host-key inspection, `known_hosts` management, and `~/.ssh/config` import.
//!
//! Security invariants (`CONTRIBUTING.md`):
//! - Never disables or weakens `StrictHostKeyChecking`.
//! - Never auto-trusts a server key: probing only reads the server's public key
//!   and compares it against `known_hosts`; writing to `known_hosts` requires an
//!   explicit user decision in the UI.
//! - Every imported `~/.ssh/config` field passes `crate::security` validation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use russh::client;
use russh::keys::ssh_key::{HashAlg, PublicKey};
use russh::keys::{check_known_hosts_path, Error as KeyError};

use crate::domain::SshSpec;
use crate::error::{AppError, AppResult};
use crate::security::{
    build_ssh_argv, validate_host, validate_identity_file, validate_port, validate_proxy_jump,
    validate_username,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustStatus {
    Trusted,
    Unknown,
    Changed { conflicting_lines: Vec<usize> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbedHostKey {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint_sha256: String,
    pub public_key_openssh: String,
    pub status: TrustStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostEntry {
    pub line_number: usize,
    pub hosts_pattern: String,
    pub algorithm: String,
    pub fingerprint_sha256: String,
    pub public_key_openssh: String,
    pub comment: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConfigEntry {
    pub alias: String,
    pub hostname: String,
    pub port: u16,
    pub user: Option<String>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

pub fn default_known_hosts_path() -> PathBuf {
    crate::platform::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh")
        .join("known_hosts")
}

pub fn default_ssh_config_path() -> PathBuf {
    crate::platform::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh")
        .join("config")
}

/// Format the host token as OpenSSH writes it in `known_hosts`.
pub fn format_known_host_token(host: &str, port: u16) -> AppResult<String> {
    let host = validate_host(host)?;
    let port = validate_port(port)?;
    if port == 22 {
        Ok(host)
    } else {
        let clean = host.trim_start_matches('[').trim_end_matches(']');
        Ok(format!("[{clean}]:{port}"))
    }
}

/// Check whether a single `known_hosts` host pattern list matches `(host, port)`.
pub fn host_pattern_matches(hosts_field: &str, host: &str, port: u16) -> bool {
    if hosts_field.starts_with("|1|") {
        // Hashed entries are handled by `russh::keys::check_known_hosts_path` during probe.
        return false;
    }
    let clean = host.trim_start_matches('[').trim_end_matches(']');
    let bracketed_port = format!("[{clean}]:{port}");
    for pat in hosts_field.split(',') {
        let pat = pat.trim();
        if port == 22 && (pat.eq_ignore_ascii_case(clean) || pat.eq_ignore_ascii_case(host)) {
            return true;
        }
        if pat.eq_ignore_ascii_case(&bracketed_port) {
            return true;
        }
    }
    false
}

/// Parse a `known_hosts` file into structured entries with SHA-256 fingerprints.
pub fn parse_known_hosts(contents: &str) -> Vec<KnownHostEntry> {
    let mut out = Vec::new();
    for (idx, raw) in contents.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('@') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hosts_pattern) = parts.next() else {
            continue;
        };
        let Some(alg) = parts.next() else {
            continue;
        };
        let Some(b64) = parts.next() else {
            continue;
        };
        let comment: Vec<&str> = parts.collect();
        let key_str = format!("{alg} {b64}");
        let (algorithm, fingerprint_sha256, public_key_openssh) =
            match PublicKey::from_openssh(&key_str) {
                Ok(pk) => (
                    pk.algorithm().as_str().to_string(),
                    pk.fingerprint(HashAlg::Sha256).to_string(),
                    key_str,
                ),
                Err(_) => (alg.to_string(), "(unparsed key)".to_string(), key_str),
            };
        out.push(KnownHostEntry {
            line_number: idx + 1,
            hosts_pattern: hosts_pattern.to_string(),
            algorithm,
            fingerprint_sha256,
            public_key_openssh,
            comment: comment.join(" "),
        });
    }
    out
}

pub fn load_known_hosts(path: &Path) -> AppResult<Vec<KnownHostEntry>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path).map_err(AppError::Io)?;
    Ok(parse_known_hosts(&text))
}

struct ProbeHandler {
    captured: Arc<Mutex<Option<PublicKey>>>,
}

impl client::Handler for ProbeHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        *self.captured.lock() = Some(server_public_key.clone());
        // Always decline after capturing the public key so we never proceed to auth during a probe.
        Ok(false)
    }
}

/// Connect to `host:port`, perform only the SSH key-exchange to capture the server's
/// host key and SHA-256 fingerprint, and compare it against `known_hosts_path`.
pub fn probe_host_key(
    host: &str,
    port: u16,
    known_hosts_path: &Path,
    timeout: Duration,
) -> AppResult<ProbedHostKey> {
    let host = validate_host(host)?;
    let port = validate_port(port)?;
    let tcp_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let captured: Arc<Mutex<Option<PublicKey>>> = Arc::new(Mutex::new(None));
    let captured_ref = captured.clone();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(AppError::Io)?;

    let connect_outcome = rt.block_on(async move {
        let config = Arc::new(client::Config::default());
        let handler = ProbeHandler {
            captured: captured_ref,
        };
        tokio::time::timeout(
            timeout,
            client::connect(config, (tcp_host.as_str(), port), handler),
        )
        .await
    });

    if connect_outcome.is_err() {
        return Err(AppError::Validation(format!(
            "Timed out probing SSH host key on {host}:{port}"
        )));
    }

    let Some(pk) = captured.lock().clone() else {
        let err_msg = match connect_outcome {
            Ok(Err(e)) => e.to_string(),
            _ => "server closed connection before sending host key".to_string(),
        };
        return Err(AppError::Validation(format!(
            "Could not read SSH host key from {host}:{port}: {err_msg}"
        )));
    };

    let algorithm = pk.algorithm().as_str().to_string();
    let fingerprint_sha256 = pk.fingerprint(HashAlg::Sha256).to_string();
    let public_key_openssh = pk
        .to_openssh()
        .map_err(|e| AppError::Validation(format!("Invalid server public key encoding: {e}")))?;

    let status = if !known_hosts_path.exists() {
        TrustStatus::Unknown
    } else {
        match check_known_hosts_path(&host, port, &pk, known_hosts_path) {
            Ok(true) => TrustStatus::Trusted,
            Ok(false) => TrustStatus::Unknown,
            Err(KeyError::KeyChanged { line }) => TrustStatus::Changed {
                conflicting_lines: vec![line],
            },
            Err(_) => {
                // Fallback line check for unhashed entries.
                let existing = fs::read_to_string(known_hosts_path).unwrap_or_default();
                let conflicts: Vec<usize> = existing
                    .lines()
                    .enumerate()
                    .filter_map(|(i, line)| {
                        let first = line.split_whitespace().next()?;
                        host_pattern_matches(first, &host, port).then_some(i + 1)
                    })
                    .collect();
                if conflicts.is_empty() {
                    TrustStatus::Unknown
                } else {
                    TrustStatus::Changed {
                        conflicting_lines: conflicts,
                    }
                }
            }
        }
    };

    Ok(ProbedHostKey {
        host,
        port,
        algorithm,
        fingerprint_sha256,
        public_key_openssh,
        status,
    })
}

fn ensure_ssh_dir(known_hosts_path: &Path) -> AppResult<()> {
    if let Some(parent) = known_hosts_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(AppError::Io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }
    Ok(())
}

fn write_known_hosts_atomic(path: &Path, contents: &str) -> AppResult<()> {
    ensure_ssh_dir(path)?;
    let tmp = path.with_extension("opsterm.tmp");
    {
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp).map_err(AppError::Io)?;
        file.write_all(contents.as_bytes()).map_err(AppError::Io)?;
        file.sync_all().map_err(AppError::Io)?;
    }
    fs::rename(&tmp, path).map_err(AppError::Io)?;
    Ok(())
}

/// Remove 1-based line numbers from `known_hosts` atomically.
pub fn remove_known_host_lines(path: &Path, remove_lines: &[usize]) -> AppResult<usize> {
    if !path.exists() || remove_lines.is_empty() {
        return Ok(0);
    }
    let existing = fs::read_to_string(path).map_err(AppError::Io)?;
    let mut kept = Vec::new();
    let mut removed = 0usize;
    for (idx, line) in existing.lines().enumerate() {
        if remove_lines.contains(&(idx + 1)) {
            removed += 1;
        } else {
            kept.push(line);
        }
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    write_known_hosts_atomic(path, &out)?;
    Ok(removed)
}

/// Explicitly trust `public_key_openssh` for `(host, port)`, optionally replacing
/// `replace_lines` when the user confirms a rotated/rebuilt host key.
pub fn trust_host_key(
    path: &Path,
    host: &str,
    port: u16,
    public_key_openssh: &str,
    replace_lines: &[usize],
) -> AppResult<()> {
    let token = format_known_host_token(host, port)?;
    let pk = PublicKey::from_openssh(public_key_openssh.trim())
        .map_err(|e| AppError::Validation(format!("Invalid OpenSSH public key: {e}")))?;
    let serialized = pk
        .to_openssh()
        .map_err(|e| AppError::Validation(format!("Public key serialization error: {e}")))?;

    let existing = if path.exists() {
        fs::read_to_string(path).map_err(AppError::Io)?
    } else {
        String::new()
    };
    let mut lines: Vec<String> = existing
        .lines()
        .enumerate()
        .filter(|(i, _)| !replace_lines.contains(&(i + 1)))
        .map(|(_, l)| l.to_string())
        .collect();
    let new_line = format!("{token} {serialized}");
    if !lines.iter().any(|l| l.trim() == new_line) {
        lines.push(new_line);
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    write_known_hosts_atomic(path, &out)
}

/// Detect whether an SSH failure or terminal output before immediate exit indicates
/// an untrusted or changed host key.
pub fn looks_like_host_key_failure(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || (lower.contains("is not in") && lower.contains("known_hosts"))
        || lower.contains("authenticity of host")
        || lower.contains("are you sure you want to continue connecting")
        || lower.contains("offending ") && lower.contains("known_hosts")
}

/// Extract `(algorithm, "SHA256:...")` from an OpenSSH host-authenticity prompt.
pub fn parse_openssh_prompt_fingerprint(text: &str) -> Option<(String, String)> {
    for line in text.lines() {
        if let Some(pos) = line.find("SHA256:") {
            let tail = &line[pos..];
            let fp_end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, ':' | '+' | '/' | '=')))
                .unwrap_or(tail.len());
            let candidate = tail[..fp_end].trim_end_matches('.');
            if let Some(valid) = crate::askpass::validate_sha256_fingerprint(candidate) {
                let alg = line
                    .split_whitespace()
                    .next()
                    .unwrap_or("SSH")
                    .to_uppercase();
                return Some((alg, valid.to_string()));
            }
        }
    }
    None
}

/// Extract 1-based line numbers from OpenSSH messages like
/// `Offending ED25519 key in /home/user/.ssh/known_hosts:42`.
pub fn parse_offending_known_hosts_lines(text: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for line in text.lines() {
        if let Some(pos) = line.find("known_hosts:") {
            let after = &line[pos + "known_hosts:".len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>() {
                if n > 0 && !lines.contains(&n) {
                    lines.push(n);
                }
            }
        }
    }
    lines
}

/// Probe a host's SSH key for `spec`, using fast native `russh` for direct hosts
/// and falling back to OpenSSH (`build_ssh_argv` + capture-only `SSH_ASKPASS`)
/// when `ProxyJump` is configured or when a legacy router uses older KEX/host-key
/// algorithms supported only by system OpenSSH.
pub fn probe_host_key_for_spec(
    spec: &SshSpec,
    known_hosts_path: &Path,
    timeout: Duration,
) -> AppResult<ProbedHostKey> {
    let has_jump = spec
        .proxy_jump
        .as_deref()
        .is_some_and(|j| !j.trim().is_empty());
    if !has_jump {
        if let Ok(probed) = probe_host_key(&spec.host, spec.port, known_hosts_path, timeout) {
            return Ok(probed);
        }
    }
    probe_host_key_via_openssh(spec, known_hosts_path, timeout)
}

fn probe_host_key_via_openssh(
    spec: &SshSpec,
    known_hosts_path: &Path,
    timeout: Duration,
) -> AppResult<ProbedHostKey> {
    let mut probe_spec = spec.clone();
    probe_spec.connect_timeout = Some(timeout.as_secs().clamp(3, 20) as u16);
    let mut argv = build_ssh_argv(&probe_spec)?;
    if let Some(flag) = argv.get_mut(1) {
        if flag == "-tt" {
            *flag = "-T".to_string();
        }
    }
    let ask_dir = crate::askpass::create_askpass_with_approval(None, None)?;
    #[cfg(unix)]
    let script = ask_dir.join("askpass.sh");
    #[cfg(not(unix))]
    let script = ask_dir.join("askpass.cmd");

    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("SSH_ASKPASS", script)
        .env("SSH_ASKPASS_REQUIRE", "force");
    #[cfg(unix)]
    cmd.env(
        "DISPLAY",
        std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()),
    );

    let mut child = cmd.spawn().map_err(AppError::Io)?;
    let started = std::time::Instant::now();
    loop {
        if child.try_wait().map_err(AppError::Io)?.is_some() {
            break;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&ask_dir);
            return Err(AppError::Validation(format!(
                "Timed out probing SSH host key for {}:{}",
                spec.host, spec.port
            )));
        }
        std::thread::sleep(Duration::from_millis(35));
    }
    let output = child.wait_with_output().map_err(AppError::Io)?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let captured = crate::askpass::read_captured_hostkey_prompt(&ask_dir);
    let _ = fs::remove_dir_all(&ask_dir);

    if let Some(prompt_text) = captured {
        if let Some((alg, fp)) = parse_openssh_prompt_fingerprint(&prompt_text) {
            return Ok(ProbedHostKey {
                host: spec.host.clone(),
                port: spec.port,
                algorithm: alg,
                fingerprint_sha256: fp,
                public_key_openssh: String::new(),
                status: TrustStatus::Unknown,
            });
        }
    }

    if stderr
        .to_lowercase()
        .contains("remote host identification has changed")
    {
        let mut conflicts = parse_offending_known_hosts_lines(&stderr);
        if conflicts.is_empty() && known_hosts_path.exists() {
            let existing = fs::read_to_string(known_hosts_path).unwrap_or_default();
            conflicts = existing
                .lines()
                .enumerate()
                .filter_map(|(i, l)| {
                    let first = l.split_whitespace().next()?;
                    host_pattern_matches(first, &spec.host, spec.port).then_some(i + 1)
                })
                .collect();
        }
        let fp = parse_openssh_prompt_fingerprint(&stderr)
            .map(|(_, f)| f)
            .unwrap_or_else(|| "(remove conflicting key first to inspect new key)".into());
        return Ok(ProbedHostKey {
            host: spec.host.clone(),
            port: spec.port,
            algorithm: "SSH".into(),
            fingerprint_sha256: fp,
            public_key_openssh: String::new(),
            status: TrustStatus::Changed {
                conflicting_lines: conflicts,
            },
        });
    }

    // If OpenSSH reached password/auth failure without a host-key complaint, the host key IS trusted!
    let lower_err = stderr.to_lowercase();
    if lower_err.contains("permission denied") || output.status.success() {
        return Ok(ProbedHostKey {
            host: spec.host.clone(),
            port: spec.port,
            algorithm: "SSH".into(),
            fingerprint_sha256: "Matched ~/.ssh/known_hosts".into(),
            public_key_openssh: String::new(),
            status: TrustStatus::Trusted,
        });
    }

    Err(AppError::Validation(format!(
        "Could not probe SSH host key from {}:{}: {}",
        spec.host,
        spec.port,
        stderr.lines().last().unwrap_or("connection failed").trim()
    )))
}

/// Parse OpenSSH `~/.ssh/config` content into validated `SshConfigEntry` items.
/// Skips wildcard `Host` stanzas (`*`, `?`, `!`) and validates all fields via `security`.
pub fn parse_ssh_config(contents: &str) -> Vec<SshConfigEntry> {
    #[derive(Default, Clone)]
    struct RawBlock {
        aliases: Vec<String>,
        hostname: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        identity_file: Option<String>,
        proxy_jump: Option<String>,
    }

    let mut blocks: Vec<RawBlock> = Vec::new();
    let mut current = RawBlock::default();
    let mut in_match = false;

    for raw_line in contents.lines() {
        let stripped = raw_line.split('#').next().unwrap_or("").trim();
        if stripped.is_empty() {
            continue;
        }
        let (key, val) = if let Some((k, v)) = stripped.split_once('=') {
            (k.trim(), v.trim().trim_matches('"'))
        } else {
            let mut it = stripped.splitn(2, char::is_whitespace);
            let k = it.next().unwrap_or("").trim();
            let v = it.next().unwrap_or("").trim().trim_matches('"');
            (k, v)
        };
        if key.is_empty() || val.is_empty() {
            continue;
        }
        match key.to_ascii_lowercase().as_str() {
            "match" => {
                if !current.aliases.is_empty() {
                    blocks.push(current);
                    current = RawBlock::default();
                }
                in_match = true;
            }
            "host" => {
                if !current.aliases.is_empty() {
                    blocks.push(current);
                }
                in_match = false;
                let aliases: Vec<String> = val
                    .split_whitespace()
                    .filter(|a| !a.contains('*') && !a.contains('?') && !a.starts_with('!'))
                    .map(str::to_string)
                    .collect();
                current = RawBlock {
                    aliases,
                    ..Default::default()
                };
            }
            _ if in_match || current.aliases.is_empty() => {}
            "hostname" => {
                if current.hostname.is_none() {
                    current.hostname = Some(val.to_string());
                }
            }
            "user" => {
                if current.user.is_none() {
                    current.user = Some(val.to_string());
                }
            }
            "port" => {
                if current.port.is_none() {
                    current.port = val.parse::<u16>().ok();
                }
            }
            "identityfile" => {
                if current.identity_file.is_none() {
                    current.identity_file = Some(val.to_string());
                }
            }
            "proxyjump" => {
                if current.proxy_jump.is_none() && !val.eq_ignore_ascii_case("none") {
                    current.proxy_jump = Some(val.to_string());
                }
            }
            _ => {}
        }
    }
    if !current.aliases.is_empty() {
        blocks.push(current);
    }

    let mut entries = Vec::new();
    for block in blocks {
        for alias in block.aliases {
            let target_host = block
                .hostname
                .as_deref()
                .map(|h| h.replace("%h", &alias))
                .unwrap_or_else(|| alias.clone());
            let Ok(hostname) = validate_host(&target_host) else {
                continue;
            };
            let Ok(clean_alias) = validate_host(&alias) else {
                continue;
            };
            let port = block.port.unwrap_or(22);
            if validate_port(port).is_err() {
                continue;
            }
            let user = block
                .user
                .as_deref()
                .and_then(|u| validate_username(u).ok());
            let identity_file = block
                .identity_file
                .as_deref()
                .and_then(|p| validate_identity_file(p).ok());
            let proxy_jump = block
                .proxy_jump
                .as_deref()
                .and_then(|j| validate_proxy_jump(j).ok());
            entries.push(SshConfigEntry {
                alias: clean_alias,
                hostname,
                port,
                user,
                identity_file,
                proxy_jump,
            });
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    #[test]
    fn parses_and_updates_known_hosts_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let kh = dir.path().join("known_hosts");
        trust_host_key(&kh, "10.24.111.1", 22, SAMPLE_ED25519, &[]).unwrap();
        trust_host_key(&kh, "10.24.111.2", 2222, SAMPLE_ED25519, &[]).unwrap();

        let entries = load_known_hosts(&kh).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].hosts_pattern, "10.24.111.1");
        assert!(entries[0].fingerprint_sha256.starts_with("SHA256:"));
        assert_eq!(entries[1].hosts_pattern, "[10.24.111.2]:2222");

        let removed = remove_known_host_lines(&kh, &[1]).unwrap();
        assert_eq!(removed, 1);
        let after = load_known_hosts(&kh).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].hosts_pattern, "[10.24.111.2]:2222");
    }

    #[test]
    fn parses_ssh_config_and_rejects_wildcards_and_malicious_hosts() {
        let cfg = r#"
            Host *
                ServerAliveInterval 30

            Host br-apjii
                HostName 43.252.157.251
                User aryo
                Port 2222
                ProxyJump jump@10.0.0.254

            Host -oProxyCommand=evil
                HostName 10.0.0.9

            Host pe-cyber pe-idc
                User netops
        "#;
        let parsed = parse_ssh_config(cfg);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].alias, "br-apjii");
        assert_eq!(parsed[0].hostname, "43.252.157.251");
        assert_eq!(parsed[0].port, 2222);
        assert_eq!(parsed[0].user.as_deref(), Some("aryo"));
        assert_eq!(parsed[0].proxy_jump.as_deref(), Some("jump@10.0.0.254"));
        assert_eq!(parsed[1].alias, "pe-cyber");
        assert_eq!(parsed[2].alias, "pe-idc");
    }
}
