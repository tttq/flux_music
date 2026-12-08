//! 飞牛音乐兼容层的 HTTP 接口。
//!
//! 官方客户端（手机 App / 桌面端）只认 `/api/v1/**` 这一套协议：统一的
//! `{code, msg, data}` 包络、`music-token` Cookie 鉴权、固定的字段命名。
//! 这里按官方协议实现，路由挂在 `/api/v1` 前缀下，另外用一个 catch-all
//! 路由把 `/music/api/v1/**` 内部改写到 `/api/v1/**`，因此用户在客户端里
//! 填 `http://<NAS>:3080` 或 `http://<NAS>:3080/music` 都能连上。

use serde_json::{json, Value};
use topcoat::{
    context::{context, Cx},
    router::{
        error::rewrite, path_param, request::uri, response::Response, route, to_bytes, Body,
        StatusCode,
    },
    Result,
};

use crate::{
    app::AppState,
    error::AppError,
    storage::{fn_music_repo::epoch_millis, settings_repo::SettingsRepo, task_repo::TaskQuery},
};

use super::{
    library::{self, Library},
    nas_oauth, playlists,
    protocol::{
        bad_request, fail, not_found, ok, server_error, Paging, QueryMap, CODE_ADMIN_REQUIRED,
        CODE_UNKNOWN, MAX_BODY_BYTES,
    },
    session,
};

path_param!(guid);
path_param!(filename);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

/// 读取 JSON 请求体。
async fn read_json(body: Body) -> crate::error::Result<Value> {
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|error| AppError::bad_request(format!("读取请求体失败：{error}")))?;
    if bytes.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| AppError::bad_request(format!("请求体不是合法 JSON：{error}")))
}

/// 取字符串字段。
fn str_field(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// 取字符串数组字段。
fn list_field(body: &Value, key: &str) -> Vec<String> {
    body.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 需要登录的接口：返回会话或 401 响应。
async fn require_session(
    cx: &Cx,
    state: &AppState,
) -> std::result::Result<session::FnSession, Response> {
    session::authenticate(state, cx).await
}

/// 用户 VO。
fn user_vo(session: &session::FnSession) -> Value {
    json!({
        "guid": session.user_guid,
        "name": session.user_name,
        "role": session.role,
        "isBanned": false,
        "bannedUntil": Value::Null,
        "createdAt": epoch_millis(&session.created_at),
        "updatedAt": epoch_millis(&session.created_at),
        "lastAccessedAt": epoch_millis(&session.created_at),
        "trimNasUserId": Value::Null,
        "trimNasUsername": Value::Null,
        "sharedLibraryAccess": { "mode": "all", "guids": [] },
    })
}

// ─────────────────────────────── 系统信息 ───────────────────────────────

/// `GET /api/v1/sys/config`：客户端启动时先读这里。
#[route(GET "/api/v1/sys/config")]
async fn sys_config(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let config = state.config.snapshot();
    let server = server_settings(&state).await;
    let oauth = config.fn_music_server.nas_oauth_enabled();
    Ok(ok(json!({
        "nasOAuth": {
            "clientId": config.fn_music_server.nas_oauth_client_id(),
            "url": config.fn_music_server.nas_base_url(),
            "enabled": oauth,
        },
        "serverGUID": config.fn_music_server.server_guid(),
        "serverName": server.0,
        "serverVersion": crate::app::APP_VERSION,
        "mediasrvVersion": "",
        "capabilities": {
            "sharedLibrary": true,
            "playlist": true,
            "favorite": true,
            "playHistory": true,
            "lyric": false,
            "cloudScraper": false,
            "transcode": false,
        },
    })))
}

/// `GET /api/v1/sys/info`：连接状态。
#[route(GET "/api/v1/sys/info")]
async fn sys_info(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let config = state.config.snapshot();
    Ok(ok(json!({
        "connect": {
            "entitlement": "none",
            "serverVersion": crate::app::APP_VERSION,
            "nasOAuth": config.fn_music_server.nas_oauth_enabled(),
        }
    })))
}

/// `GET /api/v1/initialization/state`：兼容层永远视为已初始化。
#[route(GET "/api/v1/initialization/state")]
async fn init_state(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let server = server_settings(&state).await;
    Ok(ok(json!({
        "initialized": true,
        "serverName": server.0,
        "serverGUID": state.config.snapshot().fn_music_server.server_guid(),
    })))
}

/// `POST /api/v1/initialization/prepare`：飞牛账号授权后的准备步骤。
#[route(POST "/api/v1/initialization/prepare")]
async fn init_prepare(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let payload = read_json(body).await?;
    let code = str_field(&payload, "code");
    let device_id = str_field(&payload, "deviceId");
    if code.is_empty() {
        return Ok(bad_request("缺少飞牛授权码"));
    }
    let operator = match nas_user(&state, &code).await {
        Ok(user) => user,
        Err(error) => {
            return Ok(fail(
                StatusCode::BAD_REQUEST,
                CODE_UNKNOWN,
                &error.user_message(),
            ))
        }
    };
    let session = session::create_session(
        &state,
        &operator.user_id,
        &operator.user_name,
        "admin",
        &device_id,
        "nas",
    )
    .await?;
    session::set_token_cookie(cx, &session.token);
    Ok(ok(json!({
        "sessionId": session.token,
        "operator": { "name": session.user_name, "isAdmin": true },
    })))
}

/// `POST /api/v1/initialization/confirm`：兼容层直接确认当前管理员。
#[route(POST "/api/v1/initialization/confirm")]
async fn init_confirm(cx: &Cx, _body: Body) -> Result<Response> {
    let state = app(cx);
    let config = state.config.snapshot();
    let user_guid = session::local_user_guid(&config.auth.username);
    let session = session::create_session(
        &state,
        &user_guid,
        &config.auth.username,
        "admin",
        "init",
        "local",
    )
    .await?;
    session::set_token_cookie(cx, &session.token);
    Ok(ok(json!({
        "userToken": session.token,
        "user": user_vo(&session),
    })))
}

/// 服务器名称与语言。
async fn server_settings(state: &AppState) -> (String, String) {
    let repo = SettingsRepo::new(state.db.clone());
    let name = repo
        .get("fn_music_server_name")
        .await
        .ok()
        .flatten()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Flux Music".to_string());
    let lang = repo
        .get("fn_music_server_lang")
        .await
        .ok()
        .flatten()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "zh-CN".to_string());
    (name, lang)
}

// ─────────────────────────────── 账号 ───────────────────────────────

/// `POST /api/v1/user/password-login`：用本机账号密码登录。
///
/// 官方客户端会先把密码做一次 SHA-256，服务端两种都接受。
#[route(POST "/api/v1/user/password-login")]
async fn user_password_login(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let payload = read_json(body).await?;
    let username = str_field(&payload, "username");
    let password = str_field(&payload, "password");
    let device_id = str_field(&payload, "deviceId");
    let config = state.config.snapshot();
    if !session::verify_password(&config.auth, &password) {
        return Ok(fail(
            StatusCode::UNAUTHORIZED,
            crate::fn_music_api::protocol::CODE_UNAUTHORIZED,
            "账号或密码错误",
        ));
    }
    if username.trim() != config.auth.username.trim() {
        return Ok(fail(
            StatusCode::UNAUTHORIZED,
            crate::fn_music_api::protocol::CODE_UNAUTHORIZED,
            "账号或密码错误",
        ));
    }
    let user_guid = session::local_user_guid(&config.auth.username);
    let session = session::create_session(
        &state,
        &user_guid,
        &config.auth.username,
        "admin",
        &device_id,
        "local",
    )
    .await?;
    session::set_token_cookie(cx, &session.token);
    Ok(ok(json!({
        "userToken": session.token,
        "user": user_vo(&session),
    })))
}

/// `POST /api/v1/user/auth-login`：用飞牛账号授权码登录。
#[route(POST "/api/v1/user/auth-login")]
async fn user_auth_login(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let payload = read_json(body).await?;
    let code = str_field(&payload, "code");
    let device_id = str_field(&payload, "deviceId");
    let config = state.config.snapshot();
    if !config.fn_music_server.nas_oauth_enabled() {
        return Ok(fail(
            StatusCode::FORBIDDEN,
            CODE_ADMIN_REQUIRED,
            "未启用飞牛账号一键登录",
        ));
    }
    let user = match nas_user(&state, &code).await {
        Ok(user) => user,
        Err(error) => {
            return Ok(fail(
                StatusCode::UNAUTHORIZED,
                crate::fn_music_api::protocol::CODE_UNAUTHORIZED,
                &error.user_message(),
            ))
        }
    };
    let role = if user.user_name == config.auth.username {
        "admin"
    } else {
        "member"
    };
    let session = session::create_session(
        &state,
        &user.user_id,
        &user.user_name,
        role,
        &device_id,
        "nas",
    )
    .await?;
    session::set_token_cookie(cx, &session.token);
    Ok(ok(json!({
        "userToken": session.token,
        "user": user_vo(&session),
    })))
}

/// 用飞牛账号服务换取用户信息。
async fn nas_user(state: &AppState, code: &str) -> crate::error::Result<nas_oauth::NasUserInfo> {
    let config = state.config.snapshot();
    let socket = nas_oauth::socket_path(&config.fn_music_server.nas_accountsrv_socket)
        .ok_or_else(|| AppError::integration("飞牛账号服务不可用（未找到账号服务 socket）"))?;
    let redirect = config.fn_music_server.nas_redirect_uri();
    nas_oauth::exchange_code(
        &socket,
        &config.fn_music_server.nas_oauth_client_id(),
        &config.fn_music_server.nas_oauth_client_secret(),
        code,
        &redirect,
    )
    .await
}

/// `POST /api/v1/user/logout`：注销当前会话。
#[route(POST "/api/v1/user/logout")]
async fn user_logout(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Some(token) = session::token_from_request(cx) {
        session::repo(&state).delete_session(&token).await?;
    }
    session::clear_token_cookie(cx);
    Ok(ok(Value::Null))
}

/// `GET /api/v1/user/me`：当前用户。
#[route(GET "/api/v1/user/me")]
async fn user_me(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    match require_session(cx, &state).await {
        Ok(session) => Ok(ok(user_vo(&session))),
        Err(response) => Ok(response),
    }
}

/// `GET /api/v1/user/list`：用户列表。
#[route(GET "/api/v1/user/list")]
async fn user_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    if let Err(response) = session::require_admin(&session) {
        return Ok(response);
    }
    let config = state.config.snapshot();
    let admin = session::FnSession {
        token: String::new(),
        user_guid: session::local_user_guid(&config.auth.username),
        user_name: config.auth.username.clone(),
        role: "admin".to_string(),
        device_id: String::new(),
        source: "local".to_string(),
        created_at: session.created_at.clone(),
        expires_at: session.expires_at.clone(),
    };
    Ok(ok(json!([user_vo(&admin)])))
}

/// `GET /api/v1/user/exists`：用户是否存在。
#[route(GET "/api/v1/user/exists")]
async fn user_exists(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let guid = query.get("guid").unwrap_or_default().to_string();
    let config = state.config.snapshot();
    let exists = guid == session::local_user_guid(&config.auth.username);
    Ok(ok(json!({ "exists": exists })))
}

/// `POST /api/v1/user/create`：兼容层只有单一管理员账号。
#[route(POST "/api/v1/user/create")]
async fn user_create(cx: &Cx, _body: Body) -> Result<Response> {
    Ok(fail(
        StatusCode::FORBIDDEN,
        CODE_ADMIN_REQUIRED,
        "Flux Music 兼容层只保留一个管理员账号",
    ))
}

/// `POST /api/v1/user/edit`：兼容层只有单一管理员账号。
#[route(POST "/api/v1/user/edit")]
async fn user_edit(cx: &Cx, _body: Body) -> Result<Response> {
    Ok(fail(
        StatusCode::FORBIDDEN,
        CODE_ADMIN_REQUIRED,
        "Flux Music 兼容层只保留一个管理员账号",
    ))
}

/// `POST /api/v1/user/delete`：兼容层只有单一管理员账号。
#[route(POST "/api/v1/user/delete")]
async fn user_delete(cx: &Cx, _body: Body) -> Result<Response> {
    Ok(fail(
        StatusCode::FORBIDDEN,
        CODE_ADMIN_REQUIRED,
        "Flux Music 兼容层只保留一个管理员账号",
    ))
}

/// `POST /api/v1/user/passwd-change`：修改本机登录密码。
#[route(POST "/api/v1/user/passwd-change")]
async fn user_passwd_change(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    if let Err(response) = session::require_admin(&session) {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let password = str_field(&payload, "password");
    let mut config = state.config.snapshot();
    if let Some(problem) = crate::config::app_config::AuthConfig::password_problem(&password) {
        return Ok(bad_request(&problem));
    }
    config.auth.password = password;
    if let Err(error) = state.config.replace(config) {
        return Ok(server_error(&error.user_message()));
    }
    Ok(ok(Value::Null))
}

/// `POST /api/v1/user/unbanned`：解除封禁。兼容层没有封禁机制。
#[route(POST "/api/v1/user/unbanned")]
async fn user_unbanned(cx: &Cx, _body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(Value::Null))
}

/// `POST /api/v1/user/temp-token`：签发一次性临时令牌。
#[route(POST "/api/v1/user/temp-token")]
async fn user_temp_token(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let payload = read_json(body).await?;
    let scopes = list_field(&payload, "scopes");
    let allowed = ["track:stream", "track:hls"];
    if !scopes.is_empty() && !scopes.iter().all(|scope| allowed.contains(&scope.as_str())) {
        return Ok(bad_request("不支持的临时令牌用途"));
    }
    let temp = session::create_session_with_ttl(
        &state,
        &session.user_guid,
        &session.user_name,
        &session.role,
        &session.device_id,
        "temp",
        10,
    )
    .await?;
    Ok(ok(json!({
        "token": temp.token,
        "expiredAt": epoch_millis(&temp.expires_at),
    })))
}

// ─────────────────────────────── 曲库 ───────────────────────────────

/// `GET /api/v1/track/list`：曲目分页。
#[route(GET "/api/v1/track/list")]
async fn track_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let favorites = session::repo(&state)
        .list_favorites(&session.user_guid)
        .await
        .unwrap_or_default();
    let mut entries = library.entries.clone();
    library::sort_entries(&mut entries, &sort);
    let total = entries.len();
    let (page, has_more) = paging.page_of(&entries);
    let items = page
        .iter()
        .map(|entry| {
            library::track_vo(entry, favorites.contains(&library::track_guid(&entry.path)))
        })
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/album/list`：专辑分页。
#[route(GET "/api/v1/album/list")]
async fn album_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let albums = library.albums();
    let total = albums.len();
    let (page, has_more) = paging.page_of(&albums);
    let items = page
        .iter()
        .map(|album| library::album_vo(&album.name, &album.entries))
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/album/detail`：专辑详情。
#[route(GET "/api/v1/album/detail")]
async fn album_detail(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let library = Library::load(&state);
    match library
        .albums()
        .into_iter()
        .find(|album| library::album_guid(&album.name) == target)
    {
        Some(album) => Ok(ok(library::album_vo(&album.name, &album.entries))),
        None => Ok(not_found("专辑不存在")),
    }
}

/// `GET /api/v1/album/artist-detail/list`：某位艺术家的专辑。
#[route(GET "/api/v1/album/artist-detail/list")]
async fn album_artist_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let target = query.get("artistGUID").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let name = library
        .artists()
        .into_iter()
        .find(|artist| library::artist_guid(&artist.name) == target)
        .map(|artist| artist.name)
        .unwrap_or_default();
    let albums = library.albums_of_artist(&name);
    let total = albums.len();
    let (page, has_more) = paging.page_of(&albums);
    let items = page
        .iter()
        .map(|album| library::album_vo(&album.name, &album.entries))
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/artist/list`：艺术家分页。
#[route(GET "/api/v1/artist/list")]
async fn artist_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let artists = library.artists();
    let total = artists.len();
    let (page, has_more) = paging.page_of(&artists);
    let items = page
        .iter()
        .map(|artist| {
            let mut value = library::artist_vo(&artist.name);
            if let Some(map) = value.as_object_mut() {
                map.insert(
                    "trackCount".to_string(),
                    json!(library::artist_track_count(artist)),
                );
                map.insert(
                    "albumCount".to_string(),
                    json!(library::artist_album_count(artist)),
                );
            }
            value
        })
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/artist/list-all`：全部艺术家。
#[route(GET "/api/v1/artist/list-all")]
async fn artist_list_all(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let library = Library::load(&state);
    let items = library
        .artists()
        .iter()
        .map(|artist| library::artist_vo(&artist.name))
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "list": items, "total": items.len() })))
}

/// `GET /api/v1/artist/detail`：艺术家详情。
#[route(GET "/api/v1/artist/detail")]
async fn artist_detail(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let library = Library::load(&state);
    match library
        .artists()
        .into_iter()
        .find(|artist| library::artist_guid(&artist.name) == target)
    {
        Some(artist) => {
            let mut value = library::artist_vo(&artist.name);
            if let Some(map) = value.as_object_mut() {
                map.insert(
                    "trackCount".to_string(),
                    json!(library::artist_track_count(&artist)),
                );
                map.insert(
                    "albumCount".to_string(),
                    json!(library::artist_album_count(&artist)),
                );
            }
            Ok(ok(value))
        }
        None => Ok(not_found("艺术家不存在")),
    }
}

/// `GET /api/v1/genre/list`：风格列表。Flux Music 不记录风格。
#[route(GET "/api/v1/genre/list")]
async fn genre_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(
        json!({ "list": [], "total": 0, "sort": "", "hasMore": false }),
    ))
}

/// `GET /api/v1/track/album-detail/list`：某张专辑的曲目。
#[route(GET "/api/v1/track/album-detail/list")]
async fn track_album_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let target = query.get("albumGUID").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let album = library
        .albums()
        .into_iter()
        .find(|album| library::album_guid(&album.name) == target);
    let Some(album) = album else {
        return Ok(not_found("专辑不存在"));
    };
    let count = album.entries.len();
    let mut entries = album
        .entries
        .iter()
        .map(|entry| (*entry).clone())
        .collect::<Vec<crate::storage::music_index_repo::MusicIndexEntry>>();
    library::sort_entries(&mut entries, &sort);
    let total = entries.len();
    let (page, has_more) = paging.page_of(&entries);
    let items = page
        .iter()
        .map(|entry| library::track_vo_with_album(entry, false, count))
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/track/artist-detail/list`：某位艺术家的曲目。
#[route(GET "/api/v1/track/artist-detail/list")]
async fn track_artist_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let target = query.get("artistGUID").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let artist = library
        .artists()
        .into_iter()
        .find(|artist| library::artist_guid(&artist.name) == target);
    let Some(artist) = artist else {
        return Ok(not_found("艺术家不存在"));
    };
    let mut entries = artist
        .entries
        .iter()
        .map(|entry| (*entry).clone())
        .collect::<Vec<crate::storage::music_index_repo::MusicIndexEntry>>();
    library::sort_entries(&mut entries, &sort);
    let total = entries.len();
    let (page, has_more) = paging.page_of(&entries);
    let items = page
        .iter()
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/track/genre-detail/list`：风格下的曲目（当前为空）。
#[route(GET "/api/v1/track/genre-detail/list")]
async fn track_genre_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(
        json!({ "list": [], "total": 0, "sort": "", "hasMore": false }),
    ))
}

/// `GET /api/v1/track/playlist-detail/list`：歌单内的曲目。
#[route(GET "/api/v1/track/playlist-detail/list")]
async fn track_playlist_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let target = query.get("playlistGUID").unwrap_or_default().to_string();
    let Some(playlist) = playlists::find(&state, &target).await? else {
        return Ok(not_found("歌单不存在"));
    };
    let library = Library::load(&state);
    let favorites = session::repo(&state)
        .list_favorites(&session.user_guid)
        .await
        .unwrap_or_default();
    let mut entries: Vec<crate::storage::music_index_repo::MusicIndexEntry> = playlist
        .tracks
        .iter()
        .filter_map(|track| {
            library
                .entries
                .iter()
                .find(|entry| library::track_guid(&entry.path) == track.id)
                .cloned()
        })
        .collect();
    library::sort_entries(&mut entries, &sort);
    let total = entries.len();
    let (page, has_more) = paging.page_of(&entries);
    let items = page
        .iter()
        .map(|entry| {
            let mut value =
                library::track_vo(entry, favorites.contains(&library::track_guid(&entry.path)));
            if let Some(map) = value.as_object_mut() {
                map.insert("accessStatus".to_string(), json!(0));
            }
            value
        })
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items, total, &sort, has_more,
    )))
}

/// `GET /api/v1/track/metadata`：曲目元数据。
#[route(GET "/api/v1/track/metadata")]
async fn track_metadata(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let library = Library::load(&state);
    match library.find(&target) {
        Some(entry) => {
            let mut value = library::track_vo(entry, false);
            if let Some(map) = value.as_object_mut() {
                map.insert("songKey".to_string(), json!(entry.song_key));
                map.insert("quality".to_string(), json!(entry.quality.key()));
                map.insert("source".to_string(), json!(entry.source));
            }
            Ok(ok(value))
        }
        None => Ok(not_found("曲目不存在")),
    }
}

/// `GET /api/v1/lyric/list`：歌词。Flux Music 不内置歌词库。
#[route(GET "/api/v1/lyric/list")]
async fn lyric_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(json!({ "list": [], "total": 0 })))
}

/// `GET /api/v1/search/track`：搜索曲目。
#[route(GET "/api/v1/search/track")]
async fn search_track(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query.get("q").unwrap_or_default().to_string();
    let paging = Paging::from_query(&query);
    let library = Library::load(&state);
    let matched = library
        .entries
        .iter()
        .filter(|entry| library::matches_keyword(entry, &keyword))
        .cloned()
        .collect::<Vec<_>>();
    let total = matched.len();
    let (page, _) = paging.page_of(&matched);
    let items = page
        .iter()
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "list": items, "total": total })))
}

/// `GET /api/v1/search/album`：搜索专辑。
#[route(GET "/api/v1/search/album")]
async fn search_album(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query.get("q").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let items = library
        .albums()
        .iter()
        .filter(|album| album.name.to_lowercase().contains(&keyword.to_lowercase()))
        .map(|album| library::album_vo(&album.name, &album.entries))
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "list": items, "total": items.len() })))
}

/// `GET /api/v1/search/artist`：搜索艺术家。
#[route(GET "/api/v1/search/artist")]
async fn search_artist(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query.get("q").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let items = library
        .artists()
        .iter()
        .filter(|artist| artist.name.to_lowercase().contains(&keyword.to_lowercase()))
        .map(|artist| library::artist_vo(&artist.name))
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "list": items, "total": items.len() })))
}

/// `GET /api/v1/search/playlist`：搜索歌单。
#[route(GET "/api/v1/search/playlist")]
async fn search_playlist(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query.get("q").unwrap_or_default().to_string();
    let items = playlists::list_local(&state)
        .await?
        .iter()
        .filter(|playlist| {
            playlist
                .name
                .to_lowercase()
                .contains(&keyword.to_lowercase())
        })
        .map(playlists::playlist_vo)
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "list": items, "total": items.len() })))
}

/// `GET /api/v1/search/suggest`：搜索建议。
#[route(GET "/api/v1/search/suggest")]
async fn search_suggest(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query.get("q").unwrap_or_default().to_string();
    let library = Library::load(&state);

    let tracks = library
        .entries
        .iter()
        .filter(|entry| library::matches_keyword(entry, &keyword))
        .take(10)
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    let albums = library
        .albums()
        .iter()
        .filter(|album| album.name.to_lowercase().contains(&keyword.to_lowercase()))
        .take(10)
        .map(|album| library::album_vo(&album.name, &album.entries))
        .collect::<Vec<Value>>();
    let artists = library
        .artists()
        .iter()
        .filter(|artist| artist.name.to_lowercase().contains(&keyword.to_lowercase()))
        .take(10)
        .map(|artist| library::artist_vo(&artist.name))
        .collect::<Vec<Value>>();
    let playlist_items = playlists::list_local(&state)
        .await?
        .iter()
        .filter(|playlist| {
            playlist
                .name
                .to_lowercase()
                .contains(&keyword.to_lowercase())
        })
        .take(10)
        .map(playlists::playlist_vo)
        .collect::<Vec<Value>>();

    Ok(ok(json!({
        "track": { "total": tracks.len(), "items": tracks },
        "album": { "total": albums.len(), "items": albums },
        "artist": { "total": artists.len(), "items": artists },
        "playlist": { "total": playlist_items.len(), "items": playlist_items },
    })))
}

// ─────────────────────────────── 歌单 ───────────────────────────────

/// `GET /api/v1/playlist/list`：歌单列表。
#[route(GET "/api/v1/playlist/list")]
async fn playlist_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let sort = query.get("sort").unwrap_or_default().to_string();
    let items = playlists::list_local(&state)
        .await?
        .iter()
        .map(playlists::playlist_vo)
        .collect::<Vec<Value>>();
    let total = items.len();
    let (page, has_more) = paging.page_of(&items);
    Ok(ok(super::protocol::page_body(page, total, &sort, has_more)))
}

/// `GET /api/v1/playlist/detail`：歌单详情。
#[route(GET "/api/v1/playlist/detail")]
async fn playlist_detail(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    match playlists::find(&state, &target).await? {
        Some(playlist) => Ok(ok(playlists::playlist_vo_with_count(&playlist))),
        None => Ok(not_found("歌单不存在")),
    }
}

/// `GET /api/v1/playlist/batch-detail`：批量歌单详情。
#[route(GET "/api/v1/playlist/batch-detail")]
async fn playlist_batch_detail(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let targets = query.get_list("guids");
    let mut items = Vec::new();
    for target in targets {
        if let Some(playlist) = playlists::find(&state, &target).await? {
            items.push(playlists::playlist_vo_with_count(&playlist));
        }
    }
    Ok(ok(json!({ "list": items, "total": items.len() })))
}

/// `POST /api/v1/playlist/create`：新建歌单。
#[route(POST "/api/v1/playlist/create")]
async fn playlist_create(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let name = str_field(&payload, "name");
    if name.is_empty() {
        return Ok(bad_request("歌单名称不能为空"));
    }
    match playlists::create(&state, &name).await {
        Ok(playlist) => Ok(ok(playlists::playlist_vo(&playlist))),
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/playlist/edit`：改歌单名。
#[route(POST "/api/v1/playlist/edit")]
async fn playlist_edit(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "guid");
    let name = str_field(&payload, "name");
    match playlists::rename(&state, &target, &name).await {
        Ok(_) => Ok(ok(Value::Null)),
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/playlist/delete`：删除歌单。
#[route(POST "/api/v1/playlist/delete")]
async fn playlist_delete(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "guid");
    match playlists::delete(&state, &target).await {
        Ok(true) => Ok(ok(Value::Null)),
        Ok(false) => Ok(not_found("歌单不存在")),
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/playlist/add-track`：往歌单加歌。
#[route(POST "/api/v1/playlist/add-track")]
async fn playlist_add_track(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "guid");
    let track_guids = list_field(&payload, "trackGUIDs");
    let library = Library::load(&state);
    let mut resolved = Vec::new();
    for track_guid in &track_guids {
        if let Some(entry) = library.find(track_guid) {
            resolved.push((track_guid.clone(), entry.clone()));
        }
    }
    match playlists::add_tracks(&state, &target, &resolved).await {
        Ok(_) => {
            state.playlist_files.notify_change();
            Ok(ok(Value::Null))
        }
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/playlist/remove-track`：从歌单移除歌曲。
#[route(POST "/api/v1/playlist/remove-track")]
async fn playlist_remove_track(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "guid");
    let track_guids = list_field(&payload, "trackGUIDs");
    match playlists::remove_tracks(&state, &target, &track_guids).await {
        Ok(_) => {
            state.playlist_files.notify_change();
            Ok(ok(Value::Null))
        }
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `GET /api/v1/playlist/purge-track-count`：清空歌单会移除多少首。
#[route(GET "/api/v1/playlist/purge-track-count")]
async fn playlist_purge_count(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let count = playlists::find(&state, &target)
        .await?
        .map(|playlist| playlist.tracks.len())
        .unwrap_or(0);
    Ok(ok(json!({ "count": count })))
}

/// `POST /api/v1/playlist/purge-track`：清空歌单。
#[route(POST "/api/v1/playlist/purge-track")]
async fn playlist_purge(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "guid");
    match playlists::purge_tracks(&state, &target).await {
        Ok(_) => {
            state.playlist_files.notify_change();
            Ok(ok(Value::Null))
        }
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `GET /api/v1/favorite-track/list`：收藏列表。
#[route(GET "/api/v1/favorite-track/list")]
async fn favorite_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let favorites = session::repo(&state)
        .list_favorites(&session.user_guid)
        .await
        .unwrap_or_default();
    let library = Library::load(&state);
    let mut entries = library
        .entries
        .iter()
        .filter(|entry| favorites.contains(&library::track_guid(&entry.path)))
        .cloned()
        .collect::<Vec<_>>();
    library::sort_entries(&mut entries, query.get("sort").unwrap_or_default());
    let total = entries.len();
    let (page, has_more) = paging.page_of(&entries);
    let items = page
        .iter()
        .map(|entry| library::track_vo(entry, true))
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items,
        total,
        query.get("sort").unwrap_or_default(),
        has_more,
    )))
}

/// `POST /api/v1/favorite-track/create`：收藏。
#[route(POST "/api/v1/favorite-track/create")]
async fn favorite_create(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let payload = read_json(body).await?;
    let target = str_field(&payload, "trackGUID");
    if target.is_empty() {
        return Ok(bad_request("缺少曲目 GUID"));
    }
    session::repo(&state)
        .add_favorite(&session.user_guid, &target)
        .await?;
    Ok(ok(Value::Null))
}

/// `POST /api/v1/favorite-track/delete`：取消收藏。
#[route(POST "/api/v1/favorite-track/delete")]
async fn favorite_delete(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let payload = read_json(body).await?;
    let target = str_field(&payload, "trackGUID");
    session::repo(&state)
        .remove_favorite(&session.user_guid, &target)
        .await?;
    Ok(ok(Value::Null))
}

/// `GET /api/v1/play-history/list`：播放历史。
#[route(GET "/api/v1/play-history/list")]
async fn history_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let query = QueryMap::from_cx(cx);
    let paging = Paging::from_query(&query);
    let history = session::repo(&state)
        .list_history(&session.user_guid, 1000)
        .await
        .unwrap_or_default();
    let library = Library::load(&state);
    let mut entries = history
        .iter()
        .filter_map(|item| library.find(&item.track_guid).cloned())
        .collect::<Vec<_>>();
    library::sort_entries(&mut entries, query.get("sort").unwrap_or_default());
    let total = entries.len();
    let (page, has_more) = paging.page_of(&entries);
    let items = page
        .iter()
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    Ok(ok(super::protocol::page_body(
        &items,
        total,
        query.get("sort").unwrap_or_default(),
        has_more,
    )))
}

/// `POST /api/v1/play-history/delete`：删除播放历史。
#[route(POST "/api/v1/play-history/delete")]
async fn history_delete(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let payload = read_json(body).await?;
    let target = str_field(&payload, "trackGUID");
    if target.is_empty() {
        session::repo(&state)
            .clear_history(&session.user_guid)
            .await?;
    } else {
        session::repo(&state)
            .delete_history(&session.user_guid, &target)
            .await?;
    }
    Ok(ok(Value::Null))
}

// ─────────────────────────────── 播放 ───────────────────────────────

/// `GET /api/v1/track/stream`：按曲目 GUID 出流（支持 Range）。
#[route(GET "/api/v1/track/stream")]
async fn track_stream(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let Some(entry) = library.find(&target) else {
        return Ok(not_found("曲目不存在"));
    };
    let path = std::path::PathBuf::from(&entry.path);
    if !path.exists() {
        return Ok(not_found("音频文件不存在"));
    }
    crate::playback::file_stream::stream_audio_file(
        cx,
        &path,
        &entry.ext,
        "private, max-age=3600",
        "音频",
    )
    .await
}

/// `GET /api/v1/track/audio-info`：音频规格。
#[route(GET "/api/v1/track/audio-info")]
async fn track_audio_info(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let library = Library::load(&state);
    let Some(entry) = library.find(&target) else {
        return Ok(not_found("曲目不存在"));
    };
    let mut value = library::audio_spec(entry);
    if let Some(map) = value.as_object_mut() {
        map.insert("duration".to_string(), json!(entry.duration_secs));
    }
    Ok(ok(value))
}

/// `GET /api/v1/track/hls/{guid}/{filename}`：HLS 入口。
///
/// 兼容层不切分音频，`.m3u8` 请求返回一个指向原始音频的播放列表，
/// 其它文件名直接返回音频内容。
#[route(GET "/api/v1/track/hls/{guid}/{filename}")]
async fn track_hls(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let target = guid(cx).to_string();
    let name = filename(cx).to_string();
    let library = Library::load(&state);
    let Some(entry) = library.find(&target) else {
        return Ok(not_found("曲目不存在"));
    };
    let path = std::path::PathBuf::from(&entry.path);
    if !path.exists() {
        return Ok(not_found("音频文件不存在"));
    }
    if name.ends_with(".m3u8") {
        let playlist = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3600\n#EXTINF:3600.0,\n/api/v1/track/stream?guid={}\n#EXT-X-ENDLIST\n",
            target
        );
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/vnd.apple.mpegurl")
            .body(Body::from(playlist))
            .map_err(|error| AppError::internal(format!("构建播放列表失败：{error}")))?);
    }
    crate::playback::file_stream::stream_audio_file(
        cx,
        &path,
        &entry.ext,
        "private, max-age=3600",
        "音频",
    )
    .await
}

/// `GET /api/v1/static/cover`：封面。兼容层没有封面图，返回占位图。
#[route(GET "/api/v1/static/cover")]
async fn static_cover(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "image/png")
        .header("cache-control", "private, max-age=3600")
        .body(Body::from(placeholder_png()))
        .map_err(|error| AppError::internal(format!("构建封面响应失败：{error}")))?)
}

/// 一张 1×1 的透明 PNG，作为封面占位。
fn placeholder_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

/// `POST /api/v1/track/transcode`：兼容层不做转码，直接给原始文件。
#[route(POST "/api/v1/track/transcode")]
async fn track_transcode(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "guid");
    let library = Library::load(&state);
    if library.find(&target).is_none() {
        return Ok(not_found("曲目不存在"));
    }
    Ok(ok(json!({ "status": "ready", "errno": 0, "errmsg": "" })))
}

/// 随机播放的公共实现。
async fn roam_payload(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let library = Library::load(&state);
    let entries = &library.entries;
    if entries.is_empty() {
        return Ok(ok(json!({ "roamId": "", "total": 0 })));
    }
    let index = entries.len() / 2;
    Ok(ok(json!({
        "roamId": library::track_guid(&entries[index].path),
        "total": entries.len(),
        "index": index,
    })))
}

/// `GET /api/v1/track/roam-start`：随机播放起点。
#[route(GET "/api/v1/track/roam-start")]
async fn track_roam_start(cx: &Cx) -> Result<Response> {
    roam_payload(cx).await
}

/// `GET /api/v1/track/roam-next`：随机播放下一首。
#[route(GET "/api/v1/track/roam-next")]
async fn track_roam_next(cx: &Cx) -> Result<Response> {
    roam_payload(cx).await
}

/// `GET /api/v1/track/roam-previous`：随机播放上一首。
#[route(GET "/api/v1/track/roam-previous")]
async fn track_roam_previous(cx: &Cx) -> Result<Response> {
    roam_payload(cx).await
}

// ─────────────────────────────── 设置与其它 ───────────────────────────────

/// `GET /api/v1/settings/server`：服务器设置。
#[route(GET "/api/v1/settings/server")]
async fn settings_server_get(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let (name, lang) = server_settings(&state).await;
    Ok(ok(json!({ "name": name, "lang": lang })))
}

/// `POST /api/v1/settings/server`：保存服务器设置。
#[route(POST "/api/v1/settings/server")]
async fn settings_server_update(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let repo = SettingsRepo::new(state.db.clone());
    let name = str_field(&payload, "name");
    if !name.is_empty() {
        repo.set("fn_music_server_name", &name).await?;
    }
    let lang = str_field(&payload, "lang");
    if !lang.is_empty() {
        repo.set("fn_music_server_lang", &lang).await?;
    }
    Ok(ok(Value::Null))
}

/// `GET /api/v1/settings/user`：用户设置。
#[route(GET "/api/v1/settings/user")]
async fn settings_user_get(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(json!({
        "defaultSharedLibraryAccess": { "mode": "all", "guids": [] },
    })))
}

/// `POST /api/v1/settings/user`：保存用户设置。
#[route(POST "/api/v1/settings/user")]
async fn settings_user_update(cx: &Cx, _body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(Value::Null))
}

/// `POST /api/v1/event/report`：客户端埋点。兼容层只记录播放事件。
#[route(POST "/api/v1/event/report")]
async fn event_report(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let payload = read_json(body).await?;
    let events = payload
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for event in events {
        let event_type = str_field(&event, "eventType");
        if event_type != "track_play" && event_type != "track_playback" {
            continue;
        }
        let track = event.get("payload").and_then(|item| item.get("trackGUID"));
        let Some(track) = track.and_then(Value::as_str) else {
            continue;
        };
        session::repo(&state)
            .record_play(&session.user_guid, track)
            .await?;
    }
    Ok(ok(Value::Null))
}

/// `GET /api/v1/shared-library/list`：共享音乐库。兼容层把下载根目录当共享库。
#[route(GET "/api/v1/shared-library/list")]
async fn shared_library_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let root = state
        .config
        .resolved_paths()
        .map(|paths| paths.download_root.to_string_lossy().to_string())
        .unwrap_or_default();
    let guid = super::protocol::md5_hex(&format!("shared:{root}"));
    Ok(ok(json!([{
        "guid": guid,
        "name": "Flux Music 音乐库",
        "path": root,
        "autoDownloadLyric": false,
        "metadataPreference": "local",
        "contentLastChangedAt": 0,
        "createdAt": 0,
        "updatedAt": 0,
        "accessStatus": 0,
    }])))
}

/// `GET /api/v1/app-center/authed-dir/list`：已授权的目录。
#[route(GET "/api/v1/app-center/authed-dir/list")]
async fn authed_dir_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let root = state
        .config
        .resolved_paths()
        .map(|paths| paths.download_root.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok(ok(json!([{
        "guid": super::protocol::md5_hex(&format!("dir:{root}")),
        "name": "Flux Music 音乐库",
        "path": root,
    }])))
}

/// `GET /api/v1/task/list`：下载任务列表。
#[route(GET "/api/v1/task/list")]
async fn task_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let limit = query.get_u32("limit").unwrap_or(200).clamp(1, 1000);
    let tasks = state
        .tasks
        .list(&TaskQuery {
            status: None,
            batch_id: None,
            limit,
            offset: 0,
        })
        .await
        .unwrap_or_default();
    let items = tasks
        .iter()
        .map(|task| {
            json!({
                "id": task.id.to_string(),
                "type": "download",
                "name": task.track.display_name(),
                "total": 1,
                "successCount": usize::from(task.status.key() == "completed"),
                "failCount": usize::from(task.status.key() == "failed"),
                "done": task.status.is_terminal(),
                "cancelling": false,
                "canceled": task.status.key() == "cancelled",
                "canceledCount": 0,
                "createdAt": epoch_millis(&task.created_at.to_rfc3339()),
                "doneAt": task
                    .finished_at
                    .map(|value| epoch_millis(&value.to_rfc3339()))
                    .unwrap_or_default(),
                "ext": { "taskIds": [task.id.to_string()] },
            })
        })
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "list": items, "total": items.len() })))
}

/// `POST /api/v1/task/cancel`：取消下载任务。
#[route(POST "/api/v1/task/cancel")]
async fn task_cancel(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let ids = list_field(&payload, "taskIds");
    let mut cancelled = 0;
    for id in ids {
        if state.engine.cancel(&id).await.unwrap_or(false) {
            cancelled += 1;
        }
    }
    Ok(ok(json!({ "cancelled": cancelled })))
}

/// `POST /api/v1/task/delete`：删除任务记录。
#[route(POST "/api/v1/task/delete")]
async fn task_delete(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let ids = list_field(&payload, "taskIds");
    for id in ids {
        let _ = state.tasks.delete(&id).await;
    }
    Ok(ok(Value::Null))
}

/// `POST /api/v1/task/retry`：重试失败任务。
#[route(POST "/api/v1/task/retry")]
async fn task_retry(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let ids = list_field(&payload, "taskIds");
    let mut retried = 0;
    for id in ids {
        if state.engine.retry(&id).await.unwrap_or(false) {
            retried += 1;
        }
    }
    Ok(ok(json!({ "retried": retried })))
}

/// 路由注册。
pub fn register(builder: topcoat::router::RouterBuilder) -> topcoat::router::RouterBuilder {
    builder
        // 系统
        .route(sys_config)
        .route(sys_info)
        .route(init_state)
        .route(init_prepare)
        .route(init_confirm)
        // 账号
        .route(user_password_login)
        .route(user_auth_login)
        .route(user_logout)
        .route(user_me)
        .route(user_list)
        .route(user_exists)
        .route(user_create)
        .route(user_edit)
        .route(user_delete)
        .route(user_passwd_change)
        .route(user_unbanned)
        .route(user_temp_token)
        // 曲库
        .route(track_list)
        .route(album_list)
        .route(album_detail)
        .route(album_artist_list)
        .route(artist_list)
        .route(artist_list_all)
        .route(artist_detail)
        .route(genre_list)
        .route(track_album_list)
        .route(track_artist_list)
        .route(track_genre_list)
        .route(track_playlist_list)
        .route(track_metadata)
        .route(lyric_list)
        .route(search_track)
        .route(search_album)
        .route(search_artist)
        .route(search_playlist)
        .route(search_suggest)
        // 歌单
        .route(playlist_list)
        .route(playlist_detail)
        .route(playlist_batch_detail)
        .route(playlist_create)
        .route(playlist_edit)
        .route(playlist_delete)
        .route(playlist_add_track)
        .route(playlist_remove_track)
        .route(playlist_purge_count)
        .route(playlist_purge)
        .route(favorite_list)
        .route(favorite_create)
        .route(favorite_delete)
        .route(history_list)
        .route(history_delete)
        // 播放
        .route(track_stream)
        .route(track_audio_info)
        .route(track_hls)
        .route(static_cover)
        .route(track_transcode)
        .route(track_roam_start)
        .route(track_roam_next)
        .route(track_roam_previous)
        // 设置与其它
        .route(settings_server_get)
        .route(settings_server_update)
        .route(settings_user_get)
        .route(settings_user_update)
        .route(event_report)
        .route(shared_library_list)
        .route(authed_dir_list)
        .route(task_list)
        .route(task_cancel)
        .route(task_delete)
        .route(task_retry)
        // `/music/api/v1/**` 内部改写到 `/api/v1/**`
        .route(music_prefix)
}

/// `/music/**` → `/api/**` 的内部改写。
///
/// 用户在客户端里填 `http://<NAS>:3080/music` 时请求会落到这里，
/// 去掉 `/music` 前缀后重新走一遍路由。
#[route(* "/music/{*rest}")]
pub async fn music_prefix(cx: &Cx, body: Body) -> Result<Response> {
    let path = uri(cx).path().to_string();
    let query = uri(cx)
        .query()
        .map(|value| format!("?{value}"))
        .unwrap_or_default();
    let target = path.strip_prefix("/music").unwrap_or(path.as_str());
    let target = if target.is_empty() { "/" } else { target };
    Err(rewrite(format!("{target}{query}"), body).into())
}
