//! A fake registry on a loopback port that answers one request.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

/// The package and version every test fetches.
pub const PACKAGE: &str = "com.example.app";
pub const VERSION: &str = "1.0.0";

/// Where the registry layout puts [`PACKAGE`]@[`VERSION`].
pub const ARTIFACT_PATH: &str = "/artifacts/com.example.app/1.0.0/com.example.app-1.0.0.mpk";

/// Serves one connection with `response` verbatim. The handle yields the
/// request as received, lower-cased so headers compare without case.
pub async fn answer_once(response: Vec<u8>) -> (Url, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}/", listener.local_addr().expect("local addr"))
        .parse()
        .expect("valid url");
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut request = [0_u8; 4096];
        let read = socket.read(&mut request).await.expect("read request");
        socket.write_all(&response).await.expect("write response");
        String::from_utf8_lossy(&request[..read]).to_lowercase()
    });
    (base, handle)
}

/// An HTTP/1.1 response with `status` (e.g. `"404 Not Found"`), extra header
/// lines and `body`.
pub fn response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n", body.len());
    for header in headers {
        head.push_str(header);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}
