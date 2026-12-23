//! Test guest: each method makes one host call that waits on the runtime (`flush`, `skip`, `ready`,
//! `block`, `poll`, `udp`), only drops its streams (`drop`), or makes one of the calls that come
//! last in their interfaces (`resume`, `typed`).

use calimero::app::{files, jobs};
use wasi::cli::{stdin, stdout};
use wasi::io::poll;
use wasi::sockets::{network::IpAddressFamily, udp_create_socket};

wit_bindgen::generate!({
    inline: r#"
        package test:waits;

        world waits {
            include calimero:app/app@1.1.0;
            import wasi:cli/stdin@0.2.12;
            import wasi:sockets/udp-create-socket@0.2.12;
        }
    "#,
    path: "../../../../app-wit/wit",
    world: "test:waits/waits",
    generate_all,
});

const ABI_JSON: &[u8] = br#"{"abiVersion":1,"world":"calimero:app@1.1.0","methods":{"flush":{"kind":"call"},"skip":{"kind":"call"},"ready":{"kind":"call"},"block":{"kind":"call"},"poll":{"kind":"call"},"udp":{"kind":"call"},"drop":{"kind":"call"},"resume":{"kind":"call"},"typed":{"kind":"call"}}}"#;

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

struct App;

impl Guest for App {
    fn handle(_kind: InvocationKind, method: String, _args: Vec<u8>) -> Result<Vec<u8>, AppError> {
        match method.as_str() {
            "flush" => drop(stdout::get_stdout().blocking_flush()),
            "skip" => drop(stdin::get_stdin().blocking_skip(1)),
            "ready" => drop(stdout::get_stdout().subscribe().ready()),
            "block" => stdout::get_stdout().subscribe().block(),
            "poll" => drop(poll::poll(&[&stdout::get_stdout().subscribe()])),
            "udp" => drop(udp_create_socket::create_udp_socket(IpAddressFamily::Ipv4)),
            "drop" => drop((stdout::get_stdout(), stdin::get_stdin())),
            "resume" => drop(jobs::resume("j", None)),
            "typed" => drop(files::create_typed("text/plain")),
            _ => {
                return Err(AppError {
                    code: "NoMethod".into(),
                    message: String::new(),
                })
            }
        }
        Ok(Vec::new())
    }
}

export!(App);
