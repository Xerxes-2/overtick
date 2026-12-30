use axum::{Router, extract::State, http::HeaderMap, response::Html, routing::get};
use overtick_engine::{UserState, World};
use serde::Deserialize;
use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};

use crate::{
    diff::format_user_id,
    http::{Json, Query, extract_auth_user, insert_map_stat_user},
    http_extra::parse_page,
    runtime::ServerState,
};

/// Official seasons are months. Here a world is one.
const SEASON: &str = "world";
/// Of the official API.
const MAX_LIMIT: usize = 20;

pub(crate) fn mount_leaderboard_routes(
    router: Router<ServerState>,
    season12: bool,
) -> Router<ServerState> {
    let router = if season12 {
        router
            .route("/api/scoreboard/list", get(api_scoreboard_list))
            .route("/api/seasons/current", get(api_current_season))
    } else {
        router
    };
    router
        .route("/", get(page))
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
    fn ranking<'w>(&self, world: &'w World) -> Vec<(u64, &'w UserState)> {
        let score: fn(&World, &UserState) -> u64 = match self.mode.as_deref() {
            Some("world") => |_, u| u.gcl,
            Some("power") => |_, u| u.power,
            Some("season") => season_score,
            _ => return Vec::new(),
        };
        if self.season().is_some_and(|s| s != SEASON) {
            return Vec::new();
        }
        rank(world, score)
    }

    fn season(&self) -> Option<&str> {
        self.season.as_deref().filter(|s| !s.is_empty())
    }
}

/// Everyone who has scored, best first.
pub(crate) fn rank(world: &World, score: fn(&World, &UserState) -> u64) -> Vec<(u64, &UserState)> {
    let mut ranking: Vec<_> = world
        .users
        .values()
        .filter(|u| !u.id.is_npc())
        .map(|u| (score(world, u), u))
        .filter(|&(score, _)| score > 0)
        .collect();
    ranking.sort_by_key(|&(score, u)| (std::cmp::Reverse(score), u.id));
    ranking
}

pub(crate) fn season_score(world: &World, user: &UserState) -> u64 {
    world.season12_scores.get(&user.id).copied().unwrap_or(0)
}

fn entry(rank: usize, score: u64, user: &UserState) -> Value {
    json!({ "season": SEASON, "user": format_user_id(user.id), "score": score, "rank": rank })
}

fn page_size(limit: Option<&str>) -> usize {
    match parse_page(limit) {
        0 => MAX_LIMIT,
        n => n.min(MAX_LIMIT),
    }
}

async fn api_leaderboard_list(
    State(state): State<ServerState>,
    Query(q): Query<LeaderboardQuery>,
) -> Json<Value> {
    let world = state.world();
    let ranking = q.ranking(&world);
    let mut users = Map::new();
    let list: Vec<Value> = ranking
        .iter()
        .enumerate()
        .skip(parse_page(q.offset.as_deref()))
        .take(page_size(q.limit.as_deref()))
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

async fn page(State(state): State<ServerState>) -> Html<String> {
    let season = if state.config().enable_season12 {
        "<h1>Season score</h1>\n<table data-mode=\"season\"><tr><th>Rank<th>Player<th>Score</table>"
    } else {
        ""
    };
    Html(include_str!("leaderboard.html").replace("<!-- season -->", season))
}

#[derive(Deserialize)]
struct ScoreboardQuery {
    offset: Option<String>,
    limit: Option<String>,
    search: Option<String>,
}

/// Puts the client's page of season ranks, which `api_scoreboard_list` and `api_current_season`
/// fill, in its menu. The first two are what the client takes when a server names no features.
pub(crate) fn season_features() -> Value {
    json!([
        { "name": "market", "version": 1, "menuData": [{
            "section": 0,
            "after": "World",
            "item": { "label": "Market", "routerLink": "/market", "svg": "market" },
        }] },
        { "name": "auth", "version": 1 },
        { "name": "season12", "version": 1, "menuData": [{
            "section": 0,
            "after": "Market",
            "module": "SeasonsModule",
            "item": { "label": "Season score", "routerLink": "/seasons/rating", "svg": "score" },
        }] },
    ])
}

async fn api_scoreboard_list(
    State(state): State<ServerState>,
    Query(q): Query<ScoreboardQuery>,
) -> Json<Value> {
    let search = q.search.as_deref().unwrap_or("").trim().to_lowercase();
    let world = state.world();
    let found: Vec<_> = rank(&world, season_score)
        .into_iter()
        .zip(1..)
        .filter(|((_, u), _)| u.username.to_lowercase().contains(&search))
        .collect();
    let users: Vec<Value> = found
        .iter()
        .skip(parse_page(q.offset.as_deref()))
        .take(page_size(q.limit.as_deref()))
        .map(|&((score, u), rank)| {
            json!({ "_id": format_user_id(u.id), "username": u.username, "score": score, "rank": rank })
        })
        .collect();
    Json(json!({ "ok": 1, "users": users, "meta": { "length": found.len() } }))
}

async fn api_current_season(State(state): State<ServerState>, headers: HeaderMap) -> Json<Value> {
    let world = state.world();
    let me = extract_auth_user(&state, &headers);
    let place = rank(&world, season_score).iter().position(|(_, u)| Some(u.id) == me);
    Json(json!({
        "ok": 1,
        "_id": SEASON,
        "title": "Season 12",
        "rank": place.map(|i| i + 1),
    }))
}
