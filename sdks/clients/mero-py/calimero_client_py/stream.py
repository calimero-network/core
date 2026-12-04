"""What a streamed view's verification raises. The reader itself is core's
`StreamReader`, in the native extension (`_native.VerifiedStream`)."""

__all__ = ["STREAM_CONTENT_TYPE", "StreamError"]

STREAM_CONTENT_TYPE = "application/vnd.calimero.stream"


class StreamError(Exception):
    """A streamed answer that failed a check (`code` is `BAD_ANSWER` for a
    record or answer that is not a stream's, `TAMPERED` for bytes that are not
    what the record and trailer say, or that end early); a node's own refusal
    stays a `CloudError`. Messages carry no content."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
