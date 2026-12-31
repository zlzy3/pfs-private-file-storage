//! 错误映射：PfsError → (StatusCode, Json<ErrorBody>)（7.2 / 7.3）。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use pfs_core::{ErrorBody, PfsError};

/// 请求 ID 以扩展形式挂在响应头；中间件会改写为真实 X-Request-ID。
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

pub struct ApiError {
    pub err: PfsError,
    pub request_id: String,
}

impl ApiError {
    pub fn new(err: PfsError, request_id: impl Into<String>) -> Self {
        ApiError {
            err,
            request_id: request_id.into(),
        }
    }
}

impl From<PfsError> for ApiError {
    fn from(e: PfsError) -> Self {
        ApiError {
            err: e,
            request_id: String::new(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = ErrorBody::new(&self.err, &self.request_id);
        (status, Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::response::IntoResponse;

    #[tokio::test]
    async fn maps_error_to_contract_shape() {
        let resp = ApiError::new(PfsError::Forbidden("nope".into()), "req-9").into_response();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let bytes = to_bytes(resp.into_body(), 1024).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"]["code"], "PFS-0403");
        assert_eq!(v["error"]["message"], "nope");
        assert_eq!(v["error"]["request_id"], "req-9");
    }
}
