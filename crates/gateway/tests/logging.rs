//! What reaches the gateway's log when the API server sends what control can't read.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use control::{Control, DEFAULT_MAX_SESSION_LIFETIME};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing_subscriber::fmt::MakeWriter;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Captured {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

#[tokio::test]
async fn a_list_control_cant_read_reaches_the_log_by_uid_alone() {
    let canary = format!("canary-{}", std::process::id());
    let list = format!(
        r#"{{"apiVersion":"v1","kind":"List","metadata":{{}},"items":[{{"metadata":{{"name":"{canary}","namespace":"lemonade","uid":"uid-unread"}},"spec":"{canary}"}}]}}"#
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut read = Vec::new();
            while !read.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                if socket.read(&mut byte).await.unwrap() == 0 {
                    break;
                }
                read.push(byte[0]);
            }
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{list}",
                list.len()
            );
            _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    let logged = Captured::default();
    let _logging = tracing::subscriber::set_default(gateway::log(logged.clone()));
    let config = kube::Config::new(url.parse().unwrap());
    let (_control, _tasks) =
        Control::start(config, "lemonade", DEFAULT_MAX_SESSION_LIFETIME, None, None).unwrap();
    let text = || String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let named = |line: &str| line.contains(r#""level":"ERROR""#) && line.contains("uid-unread");
        while !text().lines().any(named) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no line named the unread object: {}", text()));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let leaked: Vec<String> = text()
        .lines()
        .filter(|line| line.contains(&canary))
        .map(str::to_owned)
        .collect();
    assert!(leaked.is_empty(), "{leaked:#?}");
}
