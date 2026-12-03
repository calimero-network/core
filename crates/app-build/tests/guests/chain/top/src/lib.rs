//! Test guest: exports `top_only`.

wit_bindgen::generate!({
    path: "../../../../../app-wit/wit",
    world: "app",
    generate_all,
});

#[link_section = "calimero:abi"]
#[used]
static ABI: [u8; 70] = *b"{\"world\":\"calimero:app@0.5.10\",\"methods\":{\"top_only\":{\"kind\":\"call\"}}}";

struct App;

impl Guest for App {
    fn handle(_kind: InvocationKind, _method: String, args: Vec<u8>) -> Result<Vec<u8>, AppError> {
        Ok(args)
    }
}

export!(App);
