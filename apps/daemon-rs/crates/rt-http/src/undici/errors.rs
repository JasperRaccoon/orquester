//! undici's errors (`lib/core/errors.js`): name, `UND_ERR_*` code and text.
use crate::socket::Socket;
use rt_core::Error;
use serde_json::json;

macro_rules! errors {
    ($($(#[$doc:meta])* $f:ident $name:literal $code:literal $text:literal;)*) => {
        $($(#[$doc])* pub fn $f() -> Error { Error::named($name, $text).with_code($code) })*
    };
}
errors! {
    headers_timeout "HeadersTimeoutError" "UND_ERR_HEADERS_TIMEOUT" "Headers Timeout Error";
    headers_overflow "HeadersOverflowError" "UND_ERR_HEADERS_OVERFLOW" "Headers Overflow Error";
    body_timeout "BodyTimeoutError" "UND_ERR_BODY_TIMEOUT" "Body Timeout Error";
    request_aborted "AbortError" "UND_ERR_ABORTED" "Request aborted";
    request_length_mismatch "RequestContentLengthMismatchError" "UND_ERR_REQ_CONTENT_LENGTH_MISMATCH" "Request body length does not match content-length header";
    response_length_mismatch "ResponseContentLengthMismatchError" "UND_ERR_RES_CONTENT_LENGTH_MISMATCH" "Response body length does not match content-length header";
    client_destroyed "ClientDestroyedError" "UND_ERR_DESTROYED" "The client is destroyed";
    client_closed "ClientClosedError" "UND_ERR_CLOSED" "The client is closed";
    response_too_large "ResponseExceededMaxSizeError" "UND_ERR_RES_EXCEEDED_MAX_SIZE" "Response content exceeded max size";
    max_origins "MaxOriginsReachedError" "UND_ERR_MAX_ORIGINS_REACHED" "Maximum allowed origins reached";
}
/// `new InvalidArgumentError(message)`.
pub fn invalid_argument(message: impl Into<String>) -> Error {
    Error::named("InvalidArgumentError", message).with_code("UND_ERR_INVALID_ARG")
}
/// `new NotSupportedError(message)`.
pub fn not_supported(message: &str) -> Error {
    Error::named("NotSupportedError", message).with_code("UND_ERR_NOT_SUPPORTED")
}
/// `new InformationalError(message)`.
pub fn informational(message: &str) -> Error {
    Error::named("InformationalError", message).with_code("UND_ERR_INFO")
}
/// `new ConnectTimeoutError(message)`.
pub fn connect_timeout(message: String) -> Error {
    Error::named("ConnectTimeoutError", message).with_code("UND_ERR_CONNECT_TIMEOUT")
}
/// `new MockNotMatchedError(message)`.
pub fn mock_not_matched(message: String) -> Error {
    Error::named("MockNotMatchedError", message).with_code("UND_MOCK_ERR_MOCK_NOT_MATCHED")
}
/// `new SocketError(message, getSocketInfo(socket))`.
pub fn socket(message: &str, socket: &Socket) -> Error {
    let net = socket.net();
    let remote = net.and_then(|s| s.remote());
    let info = json!({
        "localAddress": socket.local_address(),
        "localPort": socket.local_port(),
        "remoteAddress": remote.as_ref().map(|r| r.address.clone()),
        "remotePort": remote.as_ref().map(|r| r.port),
        "remoteFamily": remote.as_ref().map(|r| r.family.clone()),
        "timeout": rt_core::inspect::UNDEFINED,
        "bytesWritten": net.map(|s| s.bytes_written()),
        "bytesRead": net.map(|s| s.bytes_read()),
    });
    Error::named("SocketError", message).with_code("UND_ERR_SOCKET").with_prop("socket", info)
}
