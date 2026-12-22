//! The engine's private loopback control endpoint (`control.json`, docs/PROTOCOL.md), and what the window shows.
use qrcode::{QrCode, render::svg};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    time::Duration,
};

/// Where the engine listens and the secret that opens it.
#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    addr: String,
    path: String,
    secret: String,
    pub pid: u32,
}

impl Control {
    pub fn load(data: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(data.join("control.json")).ok()?;
        Self::from_json(&serde_json::from_str(&text).ok()?)
    }
    pub fn from_json(v: &Value) -> Option<Self> {
        let rest = v["url"].as_str()?.strip_prefix("http://")?;
        let (addr, path) = rest.split_once('/')?;
        Some(Self {
            addr: addr.to_owned(),
            path: format!("/{path}"),
            secret: v["secret"].as_str()?.to_owned(),
            pid: u32::try_from(v["pid"].as_u64()?).ok()?,
        })
    }
    /// One command. Plain HTTP to the loopback address only; the engine answers and closes.
    pub fn ask(&self, body: &Value) -> Result<Value, String> {
        let addr: SocketAddr = self.addr.parse().map_err(|e| format!("bad address: {e}"))?;
        if !addr.ip().is_loopback() {
            return Err("the control address is not loopback".into());
        }
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
            .map_err(|e| format!("connect: {e}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(5))))
            .map_err(|e| e.to_string())?;
        let payload = body.to_string();
        let request = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            self.path,
            self.addr,
            self.secret,
            payload.len()
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| format!("send: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("read: {e}"))?;
        parse_response(&raw)
    }
}

/// The JSON body of a `200` response.
pub fn parse_response(raw: &[u8]) -> Result<Value, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("incomplete response")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or("no status line")?;
    if status != 200 {
        return Err(format!("the engine answered {status}"));
    }
    serde_json::from_slice(&raw[split + 4..]).map_err(|e| format!("bad JSON: {e}"))
}

/// A QR code as an SVG string.
pub fn qr_svg(text: &str) -> Result<String, String> {
    let code = QrCode::new(text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(code
        .render::<svg::Color>()
        .min_dimensions(232, 232)
        .quiet_zone(true)
        .dark_color(svg::Color("#111111"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

/// What the window draws, from the engine's `status` answer and the current pairing link.
pub fn view(status: Option<&Value>, pairing: Option<(&str, &str)>, error: Option<&str>) -> Value {
    let Some(status) = status else {
        return json!({"state": if error.is_some() {"error"} else {"starting"}, "error": error});
    };
    if status["starting"].as_bool().unwrap_or(false) {
        return json!({"state": "starting"});
    }
    let list = |key: &str, fields: [&str; 2]| -> Vec<Value> {
        status[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| json!({"id": item[fields[0]], "name": item[fields[1]], "code": item["code"]}))
                    .collect()
            })
            .unwrap_or_default()
    };
    json!({
        "state": "ready",
        "version": status["version"],
        "devices": list("devices", ["deviceId", "deviceName"]),
        "pending": list("pending", ["requestId", "deviceName"]),
        "paused": status["codePairingPaused"].as_bool().unwrap_or(false),
        "uri": pairing.map(|p| p.0),
        "qr": pairing.map(|p| p.1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufRead, net::TcpListener, thread};

    #[test]
    fn reads_the_control_file() {
        let v = json!({"url":"http://127.0.0.1:5123/control","secret":"s3cret","pid":42});
        let c = Control::from_json(&v).unwrap();
        assert_eq!(
            (c.addr.as_str(), c.path.as_str(), c.pid),
            ("127.0.0.1:5123", "/control", 42)
        );
        assert!(Control::from_json(&json!({"url":"https://x/y","secret":"s","pid":1})).is_none());
        assert!(Control::from_json(&json!({"url":"http://127.0.0.1:1/c","pid":1})).is_none());
    }

    #[test]
    fn parses_ok_and_refused_responses() {
        let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n{\"ok\":true}";
        assert_eq!(parse_response(ok).unwrap(), json!({"ok":true}));
        assert!(parse_response(b"HTTP/1.1 401 Unauthorized\r\n\r\n").is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n\r\nnot json").is_err());
        assert!(parse_response(b"garbage").is_err());
    }

    #[test]
    fn asks_a_server_with_the_bearer_secret() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(socket.try_clone().unwrap());
            let mut headers = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = n.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 14\r\n\r\n{\"removed\":true}")
                .unwrap();
            (headers, String::from_utf8(body).unwrap())
        });
        let control = Control::from_json(
            &json!({"url":format!("http://127.0.0.1:{port}/control"),"secret":"abc","pid":1}),
        )
        .unwrap();
        let answer = control
            .ask(&json!({"type":"revoke","deviceId":"d1"}))
            .unwrap();
        assert_eq!(answer["removed"], true);
        let (headers, body) = server.join().unwrap();
        assert!(headers.starts_with("POST /control HTTP/1.1"));
        assert!(headers.contains("Authorization: Bearer abc"));
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["deviceId"],
            "d1"
        );
    }

    #[test]
    fn refuses_a_control_address_that_is_not_loopback() {
        let c = Control::from_json(
            &json!({"url":"http://192.168.1.5:80/control","secret":"s","pid":1}),
        )
        .unwrap();
        assert!(
            c.ask(&json!({"type":"status"}))
                .unwrap_err()
                .contains("loopback")
        );
    }

    #[test]
    fn draws_a_qr_for_a_pairing_link() {
        let svg = qr_svg("duodeck://pair?host=192.168.1.20&port=7878&fp=ab&code=cd").unwrap();
        assert!(svg.contains("<svg") && svg.contains("#111111"));
    }

    #[test]
    fn the_view_shows_phones_requests_and_the_link() {
        let status = json!({
            "version": "0.1.0", "codePairingPaused": true,
            "devices": [{"deviceId":"d1","deviceName":"Pixel","pairedAt":1}],
            "pending": [{"requestId":"r1","deviceName":"iPhone","code":"123456","expiresIn":60}],
        });
        let v = view(Some(&status), Some(("duodeck://pair?x", "<svg/>")), None);
        assert_eq!(v["state"], "ready");
        assert_eq!(v["devices"][0]["id"], "d1");
        assert_eq!(v["devices"][0]["name"], "Pixel");
        assert_eq!(v["pending"][0]["code"], "123456");
        assert_eq!(v["paused"], true);
        assert_eq!(v["uri"], "duodeck://pair?x");
        assert_eq!(
            view(Some(&json!({"starting":true})), None, None)["state"],
            "starting"
        );
        assert_eq!(view(None, None, Some("boom"))["state"], "error");
        assert_eq!(view(None, None, None)["state"], "starting");
    }
}
