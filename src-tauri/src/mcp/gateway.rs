//! Stateless Streamable HTTP framing shared by the gateway's built-in MCPs.
//! Each service checks its own access policy before reading the request body.
use axum::{
    body::to_bytes,
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

pub(crate) struct Rpc {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

pub(crate) fn error(id: Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}})).into_response()
}

pub(crate) fn success(id: Value, result: Value) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

pub(crate) fn initialize(
    params: &Value,
    versions: &[&str],
    name: &str,
    instructions: &str,
) -> Value {
    let requested = params["protocolVersion"].as_str().unwrap_or_default();
    json!({
        "protocolVersion": if versions.contains(&requested) { requested } else { versions[0] },
        "capabilities":{"tools":{}},
        "serverInfo":{"name":name,"version":env!("CARGO_PKG_VERSION")},
        "instructions":instructions,
    })
}

pub(crate) async fn parse(request: Request, versions: &[&str]) -> Result<Rpc, Response> {
    if request
        .headers()
        .get("mcp-protocol-version")
        .is_some_and(|value| {
            !value
                .to_str()
                .is_ok_and(|version| versions.contains(&version))
        })
    {
        return Err((StatusCode::BAD_REQUEST, "Unsupported MCP protocol version").into_response());
    }
    let body = to_bytes(request.into_body(), 64 * 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE.into_response())?;
    let mut message: Value =
        serde_json::from_slice(&body).map_err(|_| error(Value::Null, -32700, "Invalid JSON"))?;
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    if message["jsonrpc"] != "2.0"
        || !message["method"].is_string()
        || !(id.is_null() || id.is_string() || id.is_number())
    {
        return Err(error(Value::Null, -32600, "Invalid JSON-RPC request"));
    }
    if id.is_null() {
        return Err(StatusCode::ACCEPTED.into_response());
    }
    Ok(Rpc {
        id,
        method: message["method"].as_str().unwrap_or_default().to_owned(),
        params: message["params"].take(),
    })
}
