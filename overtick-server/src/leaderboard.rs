use axum::{Router, extract::State, response::Html, routing::get};
use overtick_engine::{UserState, World};
use serde::Deserialize;
use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};

use crate::{
    diff::format_user_id,
    http::{Json, Query, insert_map_stat_user},
    http_extra::parse_page,
    runtime::ServerState,
};

/// Official seasons are months. Here a world is one.
const SEASON: &str = "world";
/// Of the official API.
const MAX_LIMIT: usize = 20;

pub(crate) fn mount_leaderboard_routes(router: Router<ServerState>) -> Router<ServerState> {
    router
        .route("/", get(async || Html(include_str!("leaderboard.html"))))
        .route("/api/leaderboard/list", get(api_leaderboard_list))
        .route("/api/leaderboard/find", get(api_leaderboard_find))
        .route("/api/leaderboard/seasons", get(api_leaderboard_seasons))
}

#[derive(Deserialize)]
struct LeaderboardQuery {
    mode: Option<String>,
    season: Option<String>,
    username: Option<String>,
    offset: Option<String>,
    limit: Option<String>,
}

impl LeaderboardQuery {
    /// Everyone who has scored, best first.
    fn ranking<'w>(&self, world: &'w World) -> Vec<(u64, &'w UserState)> {
        let score: fn(&UserState) -> u64 = match self.mode.as_deref() {
            Some("world") => |u| u.gcl,
            Some("power") => |u| u.power,
            _ => return Vec::new(),
        };
        if self.season().is_some_and(|s| s != SEASON) {
            return Vec::new();
        }
        let mut ranking: Vec<_> = world
            .users
            .values()
            .filter(|u| !u.id.is_npc())
            .map(|u| (score(u), u))
            .filter(|&(score, _)| score > 0)
            .collect();
        ranking.sort_by_key(|&(score, u)| (std::cmp::Reverse(score), u.id));
        ranking
    }

    fn season(&self) -> Option<&str> {
        self.season.as_deref().filter(|s| !s.is_empty())
    }
}

fn entry(rank: usize, score: u64, user: &UserState) -> Value {
    json!({ "season": SEASON, "user": format_user_id(user.id), "score": score, "rank": rank })
}

async fn api_leaderboard_list(
    State(state): State<ServerState>,
    Query(q): Query<LeaderboardQuery>,
) -> Json<Value> {
    let limit = match parse_page(q.limit.as_deref()) {
        0 => MAX_LIMIT,
        n => n.min(MAX_LIMIT),
    };
    let world = state.world();
    let ranking = q.ranking(&world);
    let mut users = Map::new();
    let list: Vec<Value> = ranking
        .iter()
        .enumerate()
        .skip(parse_page(q.offset.as_deref()))
        .take(limit)
        .map(|(rank, &(score, user))| {
            insert_map_stat_user(&state, &world, user.id, &mut users);
            entry(rank, score, user)
        })
        .collect();
    Json(json!({ "ok": 1, "list": list, "count": ranking.len(), "users": users }))
}

async fn api_leaderboard_find(
    State(state): State<ServerState>,
    Query(q): Query<LeaderboardQuery>,
) -> Json<Value> {
    let name = q.username.as_deref().unwrap_or("").trim();
    let world = state.world();
    let found = q
        .ranking(&world)
        .into_iter()
        .enumerate()
        .find(|(_, (_, u))| u.username.eq_ignore_ascii_case(name))
        .map(|(rank, (score, user))| entry(rank, score, user));
    Json(match (q.season(), found) {
        (None, found) => json!({ "ok": 1, "list": found.into_iter().collect::<Vec<_>>() }),
        (Some(_), Some(mut entry)) => {
            let _ = entry.insert("ok", 1);
            entry
        }
        (Some(_), None) => json!({ "error": "result not found" }),
    })
}

async fn api_leaderboard_seasons() -> Json<Value> {
    Json(json!({ "ok": 1, "seasons": [{ "_id": SEASON, "name": "This world" }] }))
}
