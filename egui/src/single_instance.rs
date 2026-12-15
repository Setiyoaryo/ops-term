//! Reuse the running OpsTerm window for external (GNS3) console launches.
//!
//! A small per-user Unix socket lets a `--telnet` invocation hand its request
//! to the already running UI, which opens the console as a new tab instead of
//! creating another window. When no instance is listening, the launch proceeds
//! normally and starts its own listener.

use serde::{Deserialize, Serialize};
use std::sync::mpsc::{channel, Receiver};

/// One external Telnet console request received over the instance socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleRequest {
    pub host: String,
    pub port: u16,
    pub title: String,
}

impl ConsoleRequest {
    /// Rebuild the original command line so a request is validated by exactly
    /// the same rules as a first launch.
    pub fn to_args(&self) -> Vec<String> {
        vec![
            "--telnet".into(),
            self.host.clone(),
            "--port".into(),
            self.port.to_string(),
            "--title".into(),
            self.title.clone(),
        ]
    }
}

/// Forward `request` to a running instance. Returns `true` when it was accepted.
pub fn forward(request: &ConsoleRequest) -> bool {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let Ok(mut stream) = UnixStream::connect(socket_path()) else {
            return false;
        };
        let Ok(mut payload) = serde_json::to_string(request) else {
            return false;
        };
        payload.push('\n');
        stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        false
    }
}

/// Start accepting requests from future launches. `wake` repaints the UI when a
/// request arrives so the new tab appears immediately.
pub fn listen(wake: crate::repaint::Wake) -> Option<Receiver<ConsoleRequest>> {
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Read};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::{UnixListener, UnixStream};

        let path = socket_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if path.exists() {
            // A live instance owns the socket; never steal it.
            if UnixStream::connect(&path).is_ok() {
                return None;
            }
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path).ok()?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let mut line = String::new();
                if BufReader::new(&stream)
                    .take(4096)
                    .read_line(&mut line)
                    .is_err()
                {
                    continue;
                }
                if line.len() > 4096 {
                    continue;
                }
                if let Ok(request) = serde_json::from_str::<ConsoleRequest>(line.trim_end()) {
                    if tx.send(request).is_ok() {
                        wake.request();
                    }
                }
            }
        });
        Some(rx)
    }
    #[cfg(not(unix))]
    {
        let _ = wake;
        None
    }
}

/// Remove the socket when the UI shuts down cleanly.
pub fn clear() {
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(socket_path());
    }
}

#[cfg(unix)]
fn socket_path() -> std::path::PathBuf {
    crate::data_dir().join("instance.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_through_startup_parse() {
        let request = ConsoleRequest {
            host: "::1".into(),
            port: 5001,
            title: "GNS3 R1".into(),
        };
        let crate::startup::Launch::Telnet { spec, title } =
            crate::startup::parse(&request.to_args()).unwrap()
        else {
            panic!("expected telnet launch");
        };
        assert_eq!(spec.host, "::1");
        assert_eq!(spec.port, 5001);
        assert_eq!(title, "GNS3 R1");
    }

    #[test]
    fn malformed_requests_are_rejected_by_the_same_rules() {
        for request in [
            ConsoleRequest {
                host: "host name".into(),
                port: 23,
                title: "R1".into(),
            },
            ConsoleRequest {
                host: "host".into(),
                port: 0,
                title: "R1".into(),
            },
            ConsoleRequest {
                host: "host".into(),
                port: 23,
                title: "R1\nR2".into(),
            },
        ] {
            assert!(crate::startup::parse(&request.to_args()).is_err());
        }
    }
}
