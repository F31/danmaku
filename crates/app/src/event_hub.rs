//! Local structured-event stream: newline-delimited JSON over TCP on 127.0.0.1.
//! The WinForms viewer connects here; publishing is best-effort and never blocks
//! event handling for long (per-subscriber write timeout).

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct EventHub {
    subscribers: Mutex<Vec<TcpStream>>,
    port: u16,
    stop: AtomicBool,
}

impl EventHub {
    /// Bind `127.0.0.1:port` (0 = ephemeral) and start the accept loop.
    pub fn start(port: u16) -> Option<Arc<EventHub>> {
        let listener = TcpListener::bind(("127.0.0.1", port)).ok()?;
        let actual = listener.local_addr().ok()?.port();
        let hub = Arc::new(EventHub {
            subscribers: Mutex::new(Vec::new()),
            port: actual,
            stop: AtomicBool::new(false),
        });
        let h = hub.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if h.stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = conn {
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
                    if let Ok(mut subs) = h.subscribers.lock() {
                        subs.push(stream);
                    }
                }
            }
        });
        Some(hub)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Broadcast one JSON line (a trailing newline is added).
    pub fn publish(&self, line: &str) {
        let mut data = line.trim_end().as_bytes().to_vec();
        data.push(b'\n');
        let mut subs = match self.subscribers.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        subs.retain_mut(|s| s.write_all(&data).is_ok());
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn publishes_json_lines_to_subscriber() {
        let hub = EventHub::start(0).expect("bind ephemeral");
        let port = hub.port();
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        // wait for the accept loop to register the subscriber
        for _ in 0..200 {
            if hub
                .subscribers
                .lock()
                .map(|s| !s.is_empty())
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        hub.publish(r#"{"kind":"Chat","body":"hi"}"#);
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("\"kind\":\"Chat\""), "got {line:?}");
        hub.shutdown();
    }
}
