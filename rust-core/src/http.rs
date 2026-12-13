//! Preserve the resputil envelope, including HTTP 200 for business errors.
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::json;

pub fn ok(data: impl Serialize) -> Response {
    ok_msg(data, "success")
}
pub fn ok_msg(data: impl Serialize, msg: impl AsRef<str>) -> Response {
    let mut data = json!(data);
    if data.is_null() {
        data = json!({})
    }
    Json(json!({"code":200,"msg":msg.as_ref(),"data":data})).into_response()
}
pub fn fail(code: i32, msg: impl AsRef<str>) -> Response {
    Json(json!({"code":code,"msg":msg.as_ref(),"data":{}})).into_response()
}
