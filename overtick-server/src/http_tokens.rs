//! The official client's page of auth tokens, `#!/account/auth-tokens`.

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::Deserialize;
use simd_json::{OwnedValue as Value, json};

use crate::{
    http::Json,
    http_game::{ApiResult, respond, respond_blocking},
    runtime::{ListedToken, ServerError, ServerState, is_exposed},
};

pub(crate) fn mount_token_routes(router: Router<ServerState>) -> Router<ServerState> {
    router
        .route("/api/user/auth-token", get(api_list_tokens).post(api_make_token))
        .route("/api/user/delete-auth-token", post(api_delete_token))
}

type Answer = (StatusCode, Json<Value>);

/// Whether a proxy in front took this request over plain HTTP. Of a direct one we cannot tell if it
/// came through a private network.
pub(crate) fn is_plain_http(headers: &HeaderMap) -> bool {
    let protos = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok());
    // Of several proxies, the first is the one that the player reached.
    let first = protos.and_then(|protos| protos.split(',').next());
    first.is_some_and(|proto| proto.trim().eq_ignore_ascii_case("http"))
}

async fn api_list_tokens(State(state): State<ServerState>, headers: HeaderMap) -> Answer {
    let listed = |current: &str| -> ApiResult {
        let mut tokens = state.own_tokens(current)?;
        // The page shows no error when it gets no token.
        if is_exposed(current) || is_plain_http(&headers) {
            tokens.push(ListedToken {
                id: String::new(),
                title: "No new tokens here".to_owned(),
                note: "Others may read this connection: use HTTPS or ask the server's owner"
                    .to_owned(),
            });
        }
        let tokens = tokens
            .into_iter()
            .map(|t| json!({ "_id": t.id, "token": t.title, "description": t.note, "full": true }));
        Ok(json!({ "tokens": tokens.collect::<Vec<_>>() }))
    };
    current_token(&state, &headers).map_or_else(unauthorized, |current| respond(listed(&current)))
}

#[derive(Deserialize)]
struct NewToken {
    #[serde(rename = "type")]
    kind: Option<String>,
    description: Option<String>,
}

async fn api_make_token(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<NewToken>,
) -> Answer {
    let Some(current) = current_token(&state, &headers) else {
        return unauthorized();
    };
    if req.kind.as_deref() != Some("full") {
        return respond(Err(ServerError::Rejected("this server has only tokens with full access")));
    }
    if is_plain_http(&headers) {
        return respond(Err(ServerError::Rejected("others may read this connection: use HTTPS")));
    }
    respond_blocking(move || {
        let note = req.description.unwrap_or_default();
        Ok(json!({ "token": state.make_own_token(&current, note.trim())? }))
    })
    .await
}

#[derive(Deserialize)]
struct TokenId {
    #[serde(rename = "tokenId")]
    token_id: String,
}

async fn api_delete_token(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<TokenId>,
) -> Answer {
    let Some(current) = current_token(&state, &headers) else {
        return unauthorized();
    };
    respond_blocking(move || {
        state.remove_own_token(&current, &req.token_id)?;
        Ok(json!({}))
    })
    .await
}

fn current_token(state: &ServerState, headers: &HeaderMap) -> Option<String> {
    let token = headers.get("x-token")?.to_str().ok()?;
    state.authenticate(token).map(|_| token.to_owned())
}

fn unauthorized() -> Answer {
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })))
}
