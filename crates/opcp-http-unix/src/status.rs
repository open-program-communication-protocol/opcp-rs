//! Mapping between error codes and HTTP statuses.

use hyper::StatusCode;
use opcp_core::ErrorCode;

pub fn status_of(code: &ErrorCode) -> StatusCode {
    match code {
        ErrorCode::Denied => StatusCode::FORBIDDEN,
        ErrorCode::NotAccepted => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ErrorCode::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Unsupported => StatusCode::NOT_IMPLEMENTED,
        ErrorCode::UnsupportedVersion | ErrorCode::Invalid => StatusCode::BAD_REQUEST,
        ErrorCode::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        ErrorCode::Program(_) => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

/// The code for a status when the body does not contain an error: `400` and
/// `405` are `invalid`, `404` is `unsupported`, another status of the table
/// is its code, and `422` and any other status are `failed`. `404` with
/// `not_found` in the body is `not_found`.
pub fn code_of(status: StatusCode) -> ErrorCode {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::METHOD_NOT_ALLOWED => ErrorCode::Invalid,
        StatusCode::NOT_FOUND => ErrorCode::Unsupported,
        s => ErrorCode::ALL
            .into_iter()
            .find(|c| status_of(c) == s)
            .unwrap_or(ErrorCode::Failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        for (code, status) in [
            ("denied", 403),
            ("not_accepted", 415),
            ("too_large", 413),
            ("not_found", 404),
            ("unsupported", 501),
            ("unsupported_version", 400),
            ("invalid", 400),
            ("failed", 500),
        ] {
            assert_eq!(status_of(&ErrorCode::from_code(code)).as_u16(), status);
        }
        let busy = ErrorCode::from_program_code("busy");
        assert_eq!(status_of(&busy).as_u16(), 422);
    }

    #[test]
    fn status_without_error_body() {
        let code = |n: u16| {
            code_of(StatusCode::from_u16(n).unwrap())
                .as_str()
                .to_owned()
        };
        assert_eq!(code(400), "invalid");
        assert_eq!(code(405), "invalid");
        assert_eq!(code(404), "unsupported");
        assert_eq!(code(403), "denied");
        assert_eq!(code(415), "not_accepted");
        assert_eq!(code(413), "too_large");
        assert_eq!(code(501), "unsupported");
        assert_eq!(code(500), "failed");
        assert_eq!(code(502), "failed");
        assert_eq!(code(418), "failed");
        assert_eq!(code(422), "failed");
        assert_eq!(code(201), "failed");
    }
}
