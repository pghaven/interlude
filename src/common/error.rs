use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

/// Put in a response's extensions by `AppError::SessionRefused`: Navidrome refused
/// this person's stored token, so every session of theirs ends (#34).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedSession(pub i32);

#[derive(Debug)]
pub enum AppError {
    NotFound(String),
    Validation(Vec<String>),
    Unauthorized(String),
    /// 401 "Sign in again": Navidrome refused the stored token of the person with
    /// this user id. The `/api` layer ends all their sessions and clears the cookie.
    SessionRefused(i32),
    Forbidden(String),
    Conflict(String),
    /// 422: the request was understood but cannot be carried out, for a
    /// reason the user can act on. The message is sent to the client as is.
    Unprocessable(String),
    ServiceUnavailable(String),
    BadGateway(String),
    Internal(anyhow::Error),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, body) = match &self {
            AppError::NotFound(msg) => (StatusCode::NOT_FOUND, json!({ "error": msg })),
            AppError::Validation(errors) => (StatusCode::BAD_REQUEST, json!({ "errors": errors })),
            AppError::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, json!({ "error": msg })),
            AppError::SessionRefused(user_id) => {
                let mut resp = (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "Sign in again" })),
                )
                    .into_response();
                resp.extensions_mut().insert(RefusedSession(*user_id));
                return resp;
            }
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, json!({ "error": msg })),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, json!({ "error": msg })),
            AppError::Unprocessable(msg) => {
                (StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": msg }))
            }
            AppError::ServiceUnavailable(msg) => {
                (StatusCode::SERVICE_UNAVAILABLE, json!({ "error": msg }))
            }
            AppError::BadGateway(msg) => (StatusCode::BAD_GATEWAY, json!({ "error": msg })),
            AppError::Internal(e) => {
                tracing::error!("internal server error: {:?}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "error": "internal server error" }),
                )
            }
        };
        (status, Json(body)).into_response()
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Internal(e)
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::RowNotFound => AppError::NotFound("record not found".to_string()),
            other => AppError::Internal(anyhow::anyhow!(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn body_str(resp: Response) -> String {
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn not_found_maps_to_404() {
        let resp = AppError::NotFound("thing 42 not found".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn validation_maps_to_400() {
        let resp = AppError::Validation(vec!["size: must be >= 1".to_string()]).into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unauthorized_maps_to_401_with_only_the_given_message() {
        let resp = AppError::Unauthorized("Sign in".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body_str(resp).await, r#"{"error":"Sign in"}"#);
    }

    #[tokio::test]
    async fn forbidden_sends_only_the_given_message() {
        let resp =
            AppError::Forbidden("Only a Navidrome admin can do this".to_string()).into_response();
        assert_eq!(
            body_str(resp).await,
            r#"{"error":"Only a Navidrome admin can do this"}"#
        );
    }

    #[tokio::test]
    async fn conflict_maps_to_409() {
        let resp = AppError::Conflict("already exists".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn internal_maps_to_500() {
        let resp = AppError::Internal(anyhow::anyhow!("db timeout")).into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn internal_response_body_does_not_leak_detail() {
        let resp =
            AppError::Internal(anyhow::anyhow!("SELECT * FROM secrets WHERE id=1")).into_response();
        let body = body_str(resp).await;
        assert!(
            !body.contains("SELECT"),
            "internal detail must not appear in response body"
        );
        assert!(
            !body.contains("secrets"),
            "internal detail must not appear in response body"
        );
    }

    #[tokio::test]
    async fn sqlx_row_not_found_becomes_not_found() {
        let err: AppError = sqlx::Error::RowNotFound.into();
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn forbidden_maps_to_403() {
        let resp = AppError::Forbidden("cannot modify built-in".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn service_unavailable_maps_to_503() {
        let resp = AppError::ServiceUnavailable("search unavailable".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn bad_gateway_maps_to_502_with_only_the_given_message() {
        let resp = AppError::BadGateway("audio stream unavailable".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            body_str(resp).await,
            r#"{"error":"audio stream unavailable"}"#
        );
    }

    #[tokio::test]
    async fn unprocessable_maps_to_422_with_only_the_given_message() {
        let resp = AppError::Unprocessable("No region named \"Metal\"".to_string()).into_response();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_str(resp).await,
            r#"{"error":"No region named \"Metal\""}"#
        );
    }

    #[tokio::test]
    async fn anyhow_conversion_becomes_internal() {
        let err: AppError = anyhow::anyhow!("something broke").into();
        assert!(matches!(err, AppError::Internal(_)));
    }
}
