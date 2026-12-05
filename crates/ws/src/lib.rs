//! Faithful Rust port of `wsclient.py` — a minimal RFC6455 client (handshake, masked
//! send, receive with ping->pong and fragment reassembly). Used by every connector:
//! Douyin (ws, text JSON), Bilibili (wss, binary), WeChat/CDP (ws, text JSON).
//!
//! Behavior mirrors the original: `recv_message` returns `(opcode, payload)`; a close
//! surfaces as [`WsError::Closed`]; a read timeout surfaces as [`WsError::Timeout`].

use base64::{engine::general_purpose::STANDARD, Engine as _};
use native_tls::TlsConnector;
use rand::Rng;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BIN: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

#[derive(Debug)]
pub enum WsError {
    Closed(String),
    Timeout,
    Io(std::io::Error),
    Tls(String),
    Parse(String),
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsError::Closed(m) => write!(f, "{m}"),
            WsError::Timeout => f.write_str("timeout"),
            WsError::Io(e) => write!(f, "{e}"),
            WsError::Tls(e) => write!(f, "{e}"),
            WsError::Parse(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for WsError {}

impl From<std::io::Error> for WsError {
    fn from(e: std::io::Error) -> Self {
        if matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ) {
            WsError::Timeout
        } else {
            WsError::Io(e)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl WsUrl {
    pub fn parse(url: &str) -> Result<WsUrl, WsError> {
        let (secure, rest, default_port) = if let Some(r) = url.strip_prefix("wss://") {
            (true, r, 443)
        } else if let Some(r) = url.strip_prefix("ws://") {
            (false, r, 80)
        } else {
            return Err(WsError::Parse(format!("不支持的 URL: {url}")));
        };
        let (hostport, path) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].to_string()),
            None => (rest, "/".to_string()),
        };
        // strip userinfo, matching hostport.rsplit("@", 1)[1]
        let hostport = match hostport.rsplit_once('@') {
            Some((_, h)) => h,
            None => hostport,
        };
        let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
            let (host, after) = h
                .split_once(']')
                .ok_or_else(|| WsError::Parse(format!("IPv6 主机无效: {hostport}")))?;
            let port = match after.strip_prefix(':') {
                Some(p) if !p.is_empty() => p
                    .parse::<u16>()
                    .map_err(|_| WsError::Parse(format!("端口无效: {p}")))?,
                _ => default_port,
            };
            (host.to_string(), port)
        } else {
            match hostport.split_once(':') {
                Some((h, p)) if !p.is_empty() => (
                    h.to_string(),
                    p.parse::<u16>()
                        .map_err(|_| WsError::Parse(format!("端口无效: {p}")))?,
                ),
                Some((h, _)) => (h.to_string(), default_port),
                None => (hostport.to_string(), default_port),
            }
        };
        Ok(WsUrl {
            secure,
            host,
            port,
            path,
        })
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(t) => t,
            Stream::Tls(t) => t.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(t) => t.read(buf),
            Stream::Tls(t) => t.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(t) => t.write(buf),
            Stream::Tls(t) => t.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(t) => t.flush(),
            Stream::Tls(t) => t.flush(),
        }
    }
}

pub struct WsClient {
    url: WsUrl,
    name: String,
    extra_headers: Vec<(String, String)>,
    stream: Option<Stream>,
}

impl WsClient {
    pub fn new(
        url: &str,
        extra_headers: Option<Vec<(String, String)>>,
        name: impl Into<String>,
    ) -> Result<WsClient, WsError> {
        Ok(WsClient {
            url: WsUrl::parse(url)?,
            name: name.into(),
            extra_headers: extra_headers.unwrap_or_default(),
            stream: None,
        })
    }

    pub fn connect(&mut self, timeout: Duration) -> Result<(), WsError> {
        let addrs = (self.url.host.as_str(), self.url.port)
            .to_socket_addrs()
            .map_err(WsError::Io)?;
        let mut last_err = None;
        let mut tcp = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp =
            tcp.ok_or_else(|| {
                WsError::Io(last_err.unwrap_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "no address")
                }))
            })?;
        tcp.set_read_timeout(Some(timeout)).map_err(WsError::Io)?;
        tcp.set_write_timeout(Some(timeout)).map_err(WsError::Io)?;
        let _ = tcp.set_nodelay(true);

        let mut stream = if self.url.secure {
            let connector = TlsConnector::new().map_err(|e| WsError::Tls(e.to_string()))?;
            let tls = connector
                .connect(&self.url.host, tcp)
                .map_err(|e| WsError::Tls(e.to_string()))?;
            Stream::Tls(Box::new(tls))
        } else {
            Stream::Plain(tcp)
        };

        // Random 16-byte key; the original does not verify Sec-WebSocket-Accept.
        let key: [u8; 16] = rand::thread_rng().gen();
        let key = STANDARD.encode(key);
        let mut lines = vec![
            format!("GET {} HTTP/1.1", self.url.path),
            format!("Host: {}:{}", self.url.host, self.url.port),
            "Upgrade: websocket".to_string(),
            "Connection: Upgrade".to_string(),
            format!("Sec-WebSocket-Key: {key}"),
            "Sec-WebSocket-Version: 13".to_string(),
        ];
        let ua = self
            .extra_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("User-Agent"))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "Mozilla/5.0".to_string());
        lines.push(format!("User-Agent: {ua} "));
        for (k, v) in &self.extra_headers {
            if !k.eq_ignore_ascii_case("User-Agent") {
                lines.push(format!("{k}: {v}"));
            }
        }
        let req = format!("{}\r\n\r\n", lines.join("\r\n"));
        stream.write_all(req.as_bytes()).map_err(WsError::Io)?;
        stream.flush().map_err(WsError::Io)?;

        // Read the response head one byte at a time so no frame bytes are consumed.
        let mut buf = Vec::new();
        let mut one = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut one).map_err(WsError::Io)?;
            if n == 0 {
                return Err(WsError::Closed(format!("{}: 握手时连接被关闭", self.name)));
            }
            buf.push(one[0]);
            if buf.len() > 65536 {
                return Err(WsError::Closed(format!("{}: 握手响应异常", self.name)));
            }
        }
        let head = String::from_utf8_lossy(&buf);
        let status = head.split("\r\n").next().unwrap_or("");
        if !status.contains(" 101 ") {
            return Err(WsError::Closed(format!(
                "{}: 握手被拒绝: {status}",
                self.name
            )));
        }
        self.stream = Some(stream);
        Ok(())
    }

    fn set_read_timeout(&self, d: Option<Duration>) {
        if let Some(s) = &self.stream {
            let _ = s.tcp().set_read_timeout(d);
        }
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| WsError::Closed(format!("{}: 未连接", self.name)))?;
        let frame = encode_frame(opcode, payload, true);
        stream.write_all(&frame).map_err(WsError::Io)?;
        stream.flush().map_err(WsError::Io)
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_frame(OP_TEXT, text.as_bytes())
    }

    pub fn send_binary(&mut self, data: &[u8]) -> Result<(), WsError> {
        self.send_frame(OP_BIN, data)
    }

    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, WsError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| WsError::Closed(format!("{}: 未连接", self.name)))?;
        let mut out = vec![0u8; n];
        let mut got = 0;
        while got < n {
            match stream.read(&mut out[got..]) {
                Ok(0) => {
                    return Err(WsError::Closed(format!("{}: 连接被关闭", self.name)));
                }
                Ok(k) => got += k,
                Err(e) => return Err(WsError::from(e)),
            }
        }
        Ok(out)
    }

    /// Receive one complete message (fragments reassembled). Returns `(opcode, payload)`.
    /// Ping is answered with pong and not surfaced; close surfaces as [`WsError::Closed`].
    pub fn recv_message(&mut self, timeout: Option<Duration>) -> Result<(u8, Vec<u8>), WsError> {
        if timeout.is_some() {
            self.set_read_timeout(timeout);
        }
        let mut buffer: Vec<u8> = Vec::new();
        let mut final_op: Option<u8> = None;
        loop {
            let h = self.read_exact(2)?;
            let b1 = h[0];
            let b2 = h[1];
            let fin = b1 & 0x80 != 0;
            let opcode = b1 & 0x0F;
            let masked = b2 & 0x80 != 0;
            let mut ln = (b2 & 0x7F) as usize;
            if ln == 126 {
                let ext = self.read_exact(2)?;
                ln = u16::from_be_bytes([ext[0], ext[1]]) as usize;
            } else if ln == 127 {
                let ext = self.read_exact(8)?;
                let mut a = [0u8; 8];
                a.copy_from_slice(&ext);
                ln = u64::from_be_bytes(a) as usize;
            }
            let mask = if masked {
                Some(self.read_exact(4)?)
            } else {
                None
            };
            let mut payload = if ln > 0 {
                self.read_exact(ln)?
            } else {
                Vec::new()
            };
            if let Some(mask) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            if opcode == OP_PING {
                self.send_frame(OP_PONG, &payload)?;
                continue;
            }
            if opcode == OP_CLOSE {
                let echo = payload.iter().take(2).copied().collect::<Vec<u8>>();
                let _ = self.send_frame(OP_CLOSE, &echo);
                return Err(WsError::Closed(format!(
                    "{}: 服务端发送了 CLOSE",
                    self.name
                )));
            }
            if opcode == OP_CONT {
                if final_op.is_none() {
                    continue; // stray continuation, ignore
                }
                buffer.extend_from_slice(&payload);
            } else {
                final_op = Some(opcode);
                buffer = payload;
            }
            if fin {
                if let Some(op) = final_op {
                    return Ok((op, buffer));
                }
            }
        }
    }

    pub fn close(&mut self) {
        if let Some(stream) = self.stream.as_mut() {
            let frame = encode_frame(OP_CLOSE, &[], true);
            let _ = stream.write_all(&frame);
            let _ = stream.flush();
        }
        self.stream = None;
    }
}

/// Encode one FIN frame; client frames are masked. `mask` is random per call when true.
pub fn encode_frame(opcode: u8, payload: &[u8], mask: bool) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | opcode);
    let n = payload.len();
    let mask_bit = if mask { 0x80u8 } else { 0x00u8 };
    if n < 126 {
        frame.push(mask_bit | n as u8);
    } else if n < 65536 {
        frame.push(mask_bit | 126);
        frame.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        frame.push(mask_bit | 127);
        frame.extend_from_slice(&(n as u64).to_be_bytes());
    }
    if mask {
        let key: [u8; 4] = rand::thread_rng().gen();
        frame.extend_from_slice(&key);
        frame.extend(payload.iter().enumerate().map(|(i, b)| *b ^ key[i % 4]));
    } else {
        frame.extend_from_slice(payload);
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn url_parse() {
        let u = WsUrl::parse("ws://127.0.0.1:1089/ws/42").unwrap();
        assert_eq!(
            (u.secure, u.host.as_str(), u.port, u.path.as_str()),
            (false, "127.0.0.1", 1089, "/ws/42")
        );
        let u = WsUrl::parse("wss://broadcastlv.chat.bilibili.com/sub").unwrap();
        assert_eq!(
            (u.secure, u.host.as_str(), u.port, u.path.as_str()),
            (true, "broadcastlv.chat.bilibili.com", 443, "/sub")
        );
        let u = WsUrl::parse("ws://[::1]:9000/x").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 9000));
        assert!(WsUrl::parse("http://x").is_err());
    }

    // Decode one frame from bytes the way recv_message does (used to test codec).
    fn decode_one(bytes: &[u8]) -> (bool, u8, Vec<u8>) {
        let mut c = Cursor::new(bytes.to_vec());
        let mut h = [0u8; 2];
        c.read_exact(&mut h).unwrap();
        let fin = h[0] & 0x80 != 0;
        let op = h[0] & 0x0F;
        let masked = h[1] & 0x80 != 0;
        let mut ln = (h[1] & 0x7F) as usize;
        if ln == 126 {
            let mut e = [0u8; 2];
            c.read_exact(&mut e).unwrap();
            ln = u16::from_be_bytes(e) as usize;
        } else if ln == 127 {
            let mut e = [0u8; 8];
            c.read_exact(&mut e).unwrap();
            ln = u64::from_be_bytes(e) as usize;
        }
        let key = if masked {
            let mut k = [0u8; 4];
            c.read_exact(&mut k).unwrap();
            Some(k)
        } else {
            None
        };
        let mut p = vec![0u8; ln];
        c.read_exact(&mut p).unwrap();
        if let Some(k) = key {
            for (i, b) in p.iter_mut().enumerate() {
                *b ^= k[i % 4];
            }
        }
        (fin, op, p)
    }

    #[test]
    fn frame_roundtrip_lengths_and_masking() {
        for payload in [vec![], b"hi".to_vec(), vec![7u8; 200], vec![9u8; 70000]] {
            let f = encode_frame(OP_TEXT, &payload, true);
            let (fin, op, got) = decode_one(&f);
            assert!(fin);
            assert_eq!(op, OP_TEXT);
            assert_eq!(got, payload);
        }
        let f = encode_frame(OP_BIN, b"abc", false);
        let (_, op, got) = decode_one(&f);
        assert_eq!(op, OP_BIN);
        assert_eq!(got, b"abc");
    }

    #[test]
    fn connect_and_receive_text_over_mock_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // read handshake head
            let mut buf = Vec::new();
            let mut one = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut one).unwrap();
                buf.push(one[0]);
            }
            assert!(String::from_utf8_lossy(&buf).contains("Origin: https://live.bilibili.com"));
            s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
                .unwrap();
            // send a ping then a text frame (both unmasked server frames)
            let mut ping = vec![0x89, 3];
            ping.extend_from_slice(b"abc");
            s.write_all(&ping).unwrap();
            let mut text = vec![0x81, 5];
            text.extend_from_slice(b"hello");
            s.write_all(&text).unwrap();
            // read the client's pong (masked) — header + 4 mask + 3 payload
            let mut pong = [0u8; 9];
            s.read_exact(&mut pong).unwrap();
            assert_eq!(pong[0] & 0x0F, OP_PONG);
        });

        let mut c = WsClient::new(
            &format!("ws://127.0.0.1:{port}/sub"),
            Some(vec![(
                "Origin".to_string(),
                "https://live.bilibili.com".to_string(),
            )]),
            "t",
        )
        .unwrap();
        c.connect(Duration::from_secs(5)).unwrap();
        let (op, data) = c.recv_message(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(op, OP_TEXT);
        assert_eq!(data, b"hello");
        server.join().unwrap();
        c.close();
    }
}
