//! The methods that move bytes: a call that sends them as its body, a view that answers a
//! verified stream, a public view read from the public route. They need mero-js's
//! `callWithBody`, `viewStream` and `apps.publicViewRead`, so a module declares their transport
//! only when the app has one.

use crate::abi::{Method as AbiMethod, Wire};

/// The options and the transport of the byte methods.
pub(super) const PRELUDE: &str = r"/** Options of a byte-body call. */
export interface BodyCallOptions {
  /** A retry with the same key runs once; the client makes one when none is given. */
  idempotencyKey?: string;
  signal?: AbortSignal;
}

/** Options of a stream view or a public read: `minIndex` reads on a replica at least as new. */
export interface StreamOptions {
  minIndex?: number;
  signal?: AbortSignal;
}

/** What a stream proved once it ended whole: its length and SHA-256 (hex). */
export interface StreamedView {
  size: number;
  sha256: string;
}

/**
 * What the byte methods use of mero-js's `CalimeroClient`: `callWithBody`, `viewStream` and
 * `apps.publicViewRead`, on top of calls and views.
 */
export interface AppBytesTransport extends AppCallTransport {
  callWithBody(
    app: string,
    method: string,
    args: unknown,
    data: Uint8Array | Blob,
    options?: BodyCallOptions,
  ): Promise<{ result: unknown; index?: number; events?: { kind: string; data: unknown }[] }>;
  viewStream(app: string, method: string, args: unknown, options?: StreamOptions): AsyncGenerator<Uint8Array, StreamedView>;
  apps: AppCallTransport['apps'] & {
    publicViewRead(
      args: { app: string; method: string; args?: string; minIndex?: number },
      options?: { signal?: AbortSignal },
    ): Promise<Blob>;
  };
}
";

/// The private senders of the byte methods, after the JSON ones.
pub(super) const SENDERS: &str = r"
  async #callBody<R>(this: {class}<AppBytesTransport>, method: string, args: object, data: Uint8Array | Blob, options: BodyCallOptions): Promise<CallAnswer<R>> {
    try {
      const { result, index = 0, events = [] } = await this.#client.callWithBody(this.#app, method, args, data, options);
      return { result: result as R, index, events: events as AppEvent[] };
    } finally {
      await this.#after?.();
    }
  }

  async *#stream(this: {class}<AppBytesTransport>, method: string, args: object, options: StreamOptions): AsyncGenerator<Uint8Array, StreamedView> {
    try {
      return yield* this.#client.viewStream(this.#app, method, args, options);
    } finally {
      await this.#after?.();
    }
  }

  async #publicRead(this: {class}<AppBytesTransport>, method: string, args: object, options: StreamOptions): Promise<Blob> {
    const { minIndex, signal } = options;
    const request = { app: this.#app, method, args: JSON.stringify(args), ...(minIndex === undefined ? {} : { minIndex }) };
    try {
      return await this.#client.apps.publicViewRead(request, signal === undefined ? {} : { signal });
    } finally {
      await this.#after?.();
    }
  }
";

/// What `method` needs of the method it writes: the names and pieces `module` has worked out.
pub(super) struct Method<'a> {
    pub class: &'a str,
    pub name: &'a str,
    /// The name as a string literal.
    pub lit: &'a str,
    /// The JSON result type.
    pub ret: &'a str,
    /// `args: XArgs, `, or nothing.
    pub args_param: &'a str,
    /// `args`, or `{}`.
    pub args_value: &'a str,
    pub doc: &'a str,
}

/// A byte method as the interface declares it and the class implements it, or `None` for a
/// JSON method.
pub(super) fn method(m: &AbiMethod, w: &Method<'_>) -> Option<(String, String)> {
    let Method {
        class,
        name,
        lit,
        ret,
        args_param,
        args_value,
        doc,
    } = w;
    let (extra, options, out, body) = match m.wire() {
        Wire::CallBody => (
            "data: Uint8Array | Blob, ",
            "BodyCallOptions",
            format!("Promise<{ret}>"),
            format!("    return (await this.#callBody<{ret}>({lit}, {args_value}, data, options)).result;"),
        ),
        Wire::ViewStream => (
            "",
            "StreamOptions",
            "AsyncGenerator<Uint8Array, StreamedView>".to_owned(),
            format!("    return this.#stream({lit}, {args_value}, options);"),
        ),
        Wire::PublicRead => (
            "",
            "StreamOptions",
            "Promise<Blob>".to_owned(),
            format!("    return this.#publicRead({lit}, {args_value}, options);"),
        ),
        Wire::Call | Wire::View => return None,
    };
    let method = super::property(name);
    let asyncness = if m.wire() == Wire::ViewStream {
        ""
    } else {
        "async "
    };
    Some((
        format!("  /** {doc}. */\n  {method}({args_param}{extra}options?: {options}): {out};"),
        format!(
            "\n  /** {doc}. */\n  {asyncness}{method}(this: {class}<AppBytesTransport>, {args_param}{extra}options: {options} = {{}}): {out} {{\n{body}\n  }}"
        ),
    ))
}
