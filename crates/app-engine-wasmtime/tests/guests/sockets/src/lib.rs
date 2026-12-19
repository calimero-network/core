//! Test guest: reaches for the network through std (a TCP listener and stream, a UDP socket,
//! a name lookup), so it imports `wasi:sockets`. Each method answers the error std gave it, or
//! fails `Opened` if the socket opened.

use std::net::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket};

wit_bindgen::generate!({
    path: "../../../../app-wit/wit",
    world: "app",
    generate_all,
});

const ABI_JSON: &[u8] = br#"{"abiVersion":1,"world":"calimero:app@1.1.0","methods":{"bind":{"kind":"call"},"connect":{"kind":"call"},"udp":{"kind":"call"},"lookup":{"kind":"call"}}}"#;

#[link_section = "calimero:abi"]
#[used]
static ABI: [u8; ABI_JSON.len()] = {
    let mut out = [0u8; ABI_JSON.len()];
    let mut i = 0;
    while i < ABI_JSON.len() {
        out[i] = ABI_JSON[i];
        i += 1;
    }
    out
};

/// The error's kind as text (`PermissionDenied`), or `Opened` if there was none.
fn refused<T>(attempt: std::io::Result<T>) -> Result<Vec<u8>, AppError> {
    match attempt {
        Ok(_) => Err(AppError { code: "Opened".into(), message: String::new() }),
        Err(e) => Ok(format!("{:?}", e.kind()).into_bytes()),
    }
}

struct App;

impl Guest for App {
    fn handle(_kind: InvocationKind, method: String, _args: Vec<u8>) -> Result<Vec<u8>, AppError> {
        match method.as_str() {
            "bind" => refused(TcpListener::bind("127.0.0.1:0")),
            "connect" => refused(TcpStream::connect("127.0.0.1:9")),
            "udp" => refused(UdpSocket::bind("127.0.0.1:0")),
            "lookup" => refused("localhost:80".to_socket_addrs()),
            _ => Err(AppError { code: "NoMethod".into(), message: String::new() }),
        }
    }
}

export!(App);
