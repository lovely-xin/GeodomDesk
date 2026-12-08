use crate::hbbs_http::create_http_client_with_url;
use bytes::Bytes;
use hbb_common::{bail, config::Config, lazy_static, log, ResultType};
use reqwest::blocking::{Body, Client};
use scrap::record::RecordState;
use serde::Serialize;
use serde_json::Map;
use std::{
    fs::File,
    io::{prelude::*, SeekFrom},
    sync::{mpsc::Receiver, Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_HEADER_LEN: usize = 1024;
const SHOULD_SEND_TIME: Duration = Duration::from_secs(1);
const SHOULD_SEND_SIZE: u64 = 1024 * 1024;
const MAX_UPLOAD_CHUNK: u64 = 2 * SHOULD_SEND_SIZE;

lazy_static::lazy_static! {
    static ref ENABLE: Arc<Mutex<bool>> = Default::default();
}

pub fn is_enable() -> bool {
    ENABLE.lock().unwrap().clone()
}

pub fn run(rx: Receiver<RecordState>) {
    std::thread::spawn(move || {
        let api_server = crate::get_api_server(
            Config::get_option("api-server"),
            Config::get_option("custom-rendezvous-server"),
        );
        // This URL is used for TLS connectivity testing and fallback detection.
        let login_option_url = format!("{}/api/login-options", &api_server);
        let client = match create_http_client_with_url(&login_option_url) {
            Ok(client) => client,
            Err(error) => {
                hbb_common::log::warn!("Cannot start recording upload: {error}");
                return;
            }
        };
        let mut uploader = RecordUploader {
            client,
            api_server,
            filepath: Default::default(),
            filename: Default::default(),
            upload_size: Default::default(),
            running: Default::default(),
            last_send: Instant::now(),
        };
        loop {
            if let Err(e) = match rx.recv() {
                Ok(state) => match state {
                    RecordState::NewFile(filepath) => uploader.handle_new_file(filepath),
                    RecordState::NewFrame => {
                        if uploader.running {
                            uploader.handle_frame(false)
                        } else {
                            Ok(())
                        }
                    }
                    RecordState::WriteTail => {
                        if uploader.running {
                            uploader.handle_tail()
                        } else {
                            Ok(())
                        }
                    }
                    RecordState::RemoveFile => {
                        if uploader.running {
                            uploader.handle_remove()
                        } else {
                            Ok(())
                        }
                    }
                },
                Err(e) => {
                    log::trace!("upload thread stop: {}", e);
                    break;
                }
            } {
                uploader.running = false;
                log::error!("upload stop: {}", e);
            }
        }
    });
}

struct RecordUploader {
    client: Client,
    api_server: String,
    filepath: String,
    filename: String,
    upload_size: u64,
    running: bool,
    last_send: Instant,
}
impl RecordUploader {
    fn send<Q, B>(&self, query: &Q, body: B) -> ResultType<()>
    where
        Q: Serialize + ?Sized,
        B: Into<Body>,
    {
        match self
            .client
            .post(format!("{}/api/record", self.api_server))
            .query(query)
            .body(body)
            .send()
        {
            Ok(resp) => {
                let status = resp.status();
                if let Ok(m) = resp.json::<Map<String, serde_json::Value>>() {
                    if let Some(e) = m.get("error") {
                        bail!(e.to_string());
                    }
                }
                if !status.is_success() {
                    bail!("HTTP status {}", status);
                }
                Ok(())
            }
            Err(e) => bail!(e.to_string()),
        }
    }

    fn handle_new_file(&mut self, filepath: String) -> ResultType<()> {
        match std::path::PathBuf::from(&filepath).file_name() {
            Some(filename) => match filename.to_owned().into_string() {
                Ok(filename) => {
                    self.filename = filename.clone();
                    self.filepath = filepath.clone();
                    self.upload_size = 0;
                    self.running = true;
                    self.last_send = Instant::now();
                    self.send(&[("type", "new"), ("file", &filename)], Bytes::new())?;
                    Ok(())
                }
                Err(_) => bail!("can't parse filename:{:?}", filename),
            },
            None => bail!("can't parse filepath:{}", filepath),
        }
    }

    fn handle_frame(&mut self, flush: bool) -> ResultType<()> {
        if !flush && self.last_send.elapsed() < SHOULD_SEND_TIME {
            return Ok(());
        }
        let mut file = File::open(&self.filepath)?;
        let len = file.metadata()?.len();
        if len <= self.upload_size {
            return Ok(());
        }
        if !flush && len - self.upload_size < SHOULD_SEND_SIZE {
            return Ok(());
        }
        file.seek(SeekFrom::Start(self.upload_size))?;
        loop {
            let mut buf = Vec::new();
            let length = (&mut file).take(MAX_UPLOAD_CHUNK).read_to_end(&mut buf)?;
            if length == 0 {
                break;
            }
            self.send(
                &[
                    ("type", "part"),
                    ("file", &self.filename),
                    ("offset", &self.upload_size.to_string()),
                    ("length", &length.to_string()),
                ],
                buf,
            )?;
            self.upload_size = self.upload_size.saturating_add(length as u64);
            self.last_send = Instant::now();
            if !flush {
                break;
            }
        }
        Ok(())
    }

    fn handle_tail(&mut self) -> ResultType<()> {
        self.handle_frame(true)?;
        match File::open(&self.filepath) {
            Ok(mut file) => {
                let mut buf = vec![0u8; MAX_HEADER_LEN];
                match file.read(&mut buf) {
                    Ok(length) => {
                        buf.truncate(length);
                        self.send(
                            &[
                                ("type", "tail"),
                                ("file", &self.filename),
                                ("offset", "0"),
                                ("length", &length.to_string()),
                            ],
                            buf,
                        )?;
                        log::info!("upload success, file: {}", self.filename);
                        Ok(())
                    }
                    Err(e) => bail!(e.to_string()),
                }
            }
            Err(e) => bail!(e.to_string()),
        }
    }

    fn handle_remove(&mut self) -> ResultType<()> {
        self.send(
            &[("type", "remove"), ("file", &self.filename)],
            Bytes::new(),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn read_http_request(stream: &mut std::net::TcpStream) -> (String, usize) {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut content_len = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; content_len];
        reader.read_exact(&mut body).unwrap();
        (request_line, content_len)
    }

    #[test]
    fn flush_uploads_in_bounded_chunks_and_tracks_actual_offset() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut parts = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let (req, len) = read_http_request(&mut sock);
                sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                    .unwrap();
                parts.push((req, len));
            }
            parts
        });

        let path = std::env::temp_dir().join(format!(
            "geodom-record-upload-test-{}.webm",
            uuid::Uuid::new_v4()
        ));
        let total = (MAX_UPLOAD_CHUNK as usize) + 123;
        std::fs::write(&path, vec![0x5a; total]).unwrap();

        let mut uploader = RecordUploader {
            client: Client::builder().no_proxy().build().unwrap(),
            api_server: format!("http://{addr}"),
            filepath: path.to_string_lossy().into_owned(),
            filename: "rec.webm".to_owned(),
            upload_size: 0,
            running: true,
            last_send: Instant::now(),
        };
        let result = uploader.handle_frame(true);
        let _ = std::fs::remove_file(&path);
        result.unwrap();
        assert_eq!(uploader.upload_size, total as u64);

        let parts = server.join().unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts[0].0.contains("offset=0"));
        assert_eq!(parts[0].1, MAX_UPLOAD_CHUNK as usize);
        assert!(parts[1].0.contains(&format!("offset={MAX_UPLOAD_CHUNK}")));
        assert_eq!(parts[1].1, 123);
    }

    #[test]
    fn send_rejects_non_success_http_status_without_json_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut sock);
            sock.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nerror",
            )
            .unwrap();
        });
        let uploader = RecordUploader {
            client: Client::builder().no_proxy().build().unwrap(),
            api_server: format!("http://{addr}"),
            filepath: String::new(),
            filename: "rec.webm".to_owned(),
            upload_size: 0,
            running: true,
            last_send: Instant::now(),
        };
        let err = uploader.send(&[("type", "new")], Bytes::new()).unwrap_err();
        assert!(err.to_string().contains("500"), "unexpected error: {err}");
        server.join().unwrap();
    }
}
