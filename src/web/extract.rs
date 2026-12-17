//! Request extractors whose rejection is JSON (#42). axum's own `Json` and `Query`
//! answer a malformed body or query string in plain text, which the page cannot
//! read; these answer `AppError::Validation` (400, `{"errors": [...]}`) instead.
//! Responses keep using `axum::Json`.

use axum::{
    async_trait,
    extract::{FromRequest, FromRequestParts, Request},
    http::request::Parts,
};
use serde::de::DeserializeOwned;

use crate::common::error::AppError;

/// A JSON request body; a malformed one is a 400 with `{"errors": [...]}`.
pub struct JsonBody<T>(pub T);

#[async_trait]
impl<T, S> FromRequest<S> for JsonBody<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, AppError> {
        axum::Json::<T>::from_request(req, state)
            .await
            .map(|axum::Json(value)| JsonBody(value))
            .map_err(|rejection| AppError::Validation(vec![rejection.body_text()]))
    }
}

/// Query-string parameters; malformed ones are a 400 with `{"errors": [...]}`.
pub struct QueryParams<T>(pub T);

#[async_trait]
impl<T, S> FromRequestParts<S> for QueryParams<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, AppError> {
        axum::extract::Query::<T>::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Query(value)| QueryParams(value))
            .map_err(|rejection| AppError::Validation(vec![rejection.body_text()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request, routing::get, routing::post, Router};
    use serde::Deserialize;
    use tower::ServiceExt;

    #[derive(Deserialize)]
    struct N {
        n: i32,
    }

    async fn body(JsonBody(b): JsonBody<N>) -> String {
        b.n.to_string()
    }

    async fn query(QueryParams(q): QueryParams<N>) -> String {
        q.n.to_string()
    }

    async fn call(method: &str, uri: &str, json: bool, payload: &str) -> (u16, String) {
        let router = Router::new()
            .route("/b", post(body))
            .route("/q", get(query));
        let mut req = Request::builder().method(method).uri(uri);
        if json {
            req = req.header("content-type", "application/json");
        }
        let resp = router
            .oneshot(req.body(Body::from(payload.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn one_error(body: &str) {
        let v: serde_json::Value = serde_json::from_str(body).expect(body);
        let errors = v["errors"].as_array().expect(body);
        assert_eq!(errors.len(), 1, "{body}");
        assert!(errors[0].is_string(), "{body}");
    }

    #[tokio::test]
    async fn a_malformed_body_is_a_json_400() {
        let (status, body) = call("POST", "/b", true, "{").await;
        assert_eq!(status, 400, "{body}");
        one_error(&body);
    }

    #[tokio::test]
    async fn a_body_without_json_content_type_is_a_json_400() {
        let (status, body) = call("POST", "/b", false, r#"{"n":1}"#).await;
        assert_eq!(status, 400, "{body}");
        one_error(&body);
    }

    #[tokio::test]
    async fn a_wrong_field_type_is_a_json_400() {
        let (status, body) = call("POST", "/b", true, r#"{"n":"x"}"#).await;
        assert_eq!(status, 400, "{body}");
        one_error(&body);
    }

    #[tokio::test]
    async fn a_malformed_query_is_a_json_400() {
        let (status, body) = call("GET", "/q?n=abc", false, "").await;
        assert_eq!(status, 400, "{body}");
        one_error(&body);
    }

    #[tokio::test]
    async fn good_requests_pass() {
        assert_eq!(
            call("POST", "/b", true, r#"{"n":1}"#).await,
            (200, "1".into())
        );
        assert_eq!(call("GET", "/q?n=2", false, "").await, (200, "2".into()));
    }
}
