//! 统一错误模型：PfsError → 错误码（PFS-xxxx）与 HTTP 状态码。
//! 架构文档 7.2 / 7.3。pfs-core 不依赖 http crate，只暴露数值状态码。

use serde::Serialize;
use std::collections::BTreeMap;

/// 错误码常量（7.3 错误码表）。
pub mod codes {
    pub const BAD_REQUEST: &str = "PFS-0400";
    pub const UNAUTHORIZED: &str = "PFS-0401";
    pub const FORBIDDEN: &str = "PFS-0403";
    pub const NOT_FOUND: &str = "PFS-0404";
    pub const CONFLICT: &str = "PFS-0409";
    pub const GONE: &str = "PFS-0410";
    pub const LENGTH_REQUIRED: &str = "PFS-0411";
    pub const PAYLOAD_TOO_LARGE: &str = "PFS-0413";
    pub const UNSUPPORTED_MEDIA_TYPE: &str = "PFS-0415";
    pub const UNPROCESSABLE: &str = "PFS-0422";
    pub const TOO_MANY_REQUESTS: &str = "PFS-0429";
    pub const INTERNAL: &str = "PFS-0500";
    pub const INSUFFICIENT_STORAGE: &str = "PFS-0507";
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum PfsError {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("gone: {0}")]
    Gone(String),
    #[error("length required")]
    LengthRequired,
    #[error("payload too large: {0}")]
    PayloadTooLarge(String),
    #[error("unsupported media type: {0}")]
    UnsupportedMediaType(String),
    #[error("unprocessable: {0}")]
    Unprocessable(String),
    #[error("too many requests: {0}")]
    TooManyRequests(String),
    #[error("internal error: {0}")]
    Internal(String),
    #[error("insufficient storage: {0}")]
    InsufficientStorage(String),
}

impl PfsError {
    pub fn code(&self) -> &'static str {
        use codes::*;
        match self {
            PfsError::BadRequest(_) => BAD_REQUEST,
            PfsError::Unauthorized(_) => UNAUTHORIZED,
            PfsError::Forbidden(_) => FORBIDDEN,
            PfsError::NotFound(_) => NOT_FOUND,
            PfsError::Conflict(_) => CONFLICT,
            PfsError::Gone(_) => GONE,
            PfsError::LengthRequired => LENGTH_REQUIRED,
            PfsError::PayloadTooLarge(_) => PAYLOAD_TOO_LARGE,
            PfsError::UnsupportedMediaType(_) => UNSUPPORTED_MEDIA_TYPE,
            PfsError::Unprocessable(_) => UNPROCESSABLE,
            PfsError::TooManyRequests(_) => TOO_MANY_REQUESTS,
            PfsError::Internal(_) => INTERNAL,
            PfsError::InsufficientStorage(_) => INSUFFICIENT_STORAGE,
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            PfsError::BadRequest(_) => 400,
            PfsError::Unauthorized(_) => 401,
            PfsError::Forbidden(_) => 403,
            PfsError::NotFound(_) => 404,
            PfsError::Conflict(_) => 409,
            PfsError::Gone(_) => 410,
            PfsError::LengthRequired => 411,
            PfsError::PayloadTooLarge(_) => 413,
            PfsError::UnsupportedMediaType(_) => 415,
            PfsError::Unprocessable(_) => 422,
            PfsError::TooManyRequests(_) => 429,
            PfsError::Internal(_) => 500,
            PfsError::InsufficientStorage(_) => 507,
        }
    }

    pub fn message(&self) -> String {
        match self {
            PfsError::BadRequest(m)
            | PfsError::Unauthorized(m)
            | PfsError::Forbidden(m)
            | PfsError::NotFound(m)
            | PfsError::Conflict(m)
            | PfsError::Gone(m)
            | PfsError::PayloadTooLarge(m)
            | PfsError::UnsupportedMediaType(m)
            | PfsError::Unprocessable(m)
            | PfsError::TooManyRequests(m)
            | PfsError::Internal(m)
            | PfsError::InsufficientStorage(m) => m.clone(),
            PfsError::LengthRequired => "content-length required".to_string(),
        }
    }
}

/// 7.2 错误响应体：{"error":{code,message,request_id,details}}
#[derive(Debug, Clone, Serialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<BTreeMap<String, serde_json::Value>>,
}

impl ErrorBody {
    pub fn new(err: &PfsError, request_id: impl Into<String>) -> Self {
        ErrorBody {
            error: ErrorDetail {
                code: err.code().to_string(),
                message: err.message(),
                request_id: request_id.into(),
                details: None,
            },
        }
    }

    pub fn with_details(mut self, details: BTreeMap<String, serde_json::Value>) -> Self {
        self.error.details = Some(details);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_code_mapping_matches_contract() {
        let cases: Vec<(PfsError, u16, &str)> = vec![
            (PfsError::BadRequest("x".into()), 400, "PFS-0400"),
            (PfsError::Unauthorized("x".into()), 401, "PFS-0401"),
            (PfsError::Forbidden("x".into()), 403, "PFS-0403"),
            (PfsError::NotFound("x".into()), 404, "PFS-0404"),
            (PfsError::Conflict("x".into()), 409, "PFS-0409"),
            (PfsError::Gone("x".into()), 410, "PFS-0410"),
            (PfsError::LengthRequired, 411, "PFS-0411"),
            (PfsError::PayloadTooLarge("x".into()), 413, "PFS-0413"),
            (PfsError::UnsupportedMediaType("x".into()), 415, "PFS-0415"),
            (PfsError::Unprocessable("x".into()), 422, "PFS-0422"),
            (PfsError::TooManyRequests("x".into()), 429, "PFS-0429"),
            (PfsError::Internal("x".into()), 500, "PFS-0500"),
            (PfsError::InsufficientStorage("x".into()), 507, "PFS-0507"),
        ];
        for (e, st, code) in cases {
            assert_eq!(e.status(), st, "{:?}", e);
            assert_eq!(e.code(), code, "{:?}", e);
        }
    }

    #[test]
    fn error_body_serializes_contract_shape() {
        let body = ErrorBody::new(&PfsError::PayloadTooLarge("quota exceeded".into()), "req-1");
        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["error"]["code"], "PFS-0413");
        assert_eq!(v["error"]["message"], "quota exceeded");
        assert_eq!(v["error"]["request_id"], "req-1");
        assert!(v["error"].get("details").is_none());
    }
}
