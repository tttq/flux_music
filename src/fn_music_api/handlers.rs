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
        content::Html,
        error::rewrite,
        path_param,
        request::{original_uri, uri},
        response::Response,
        route, to_bytes, Body, StatusCode,
    },
    Result,
};

use crate::{
    app::AppState,
    error::AppError,
    storage::{
        fn_music_repo::{epoch_millis, FnUser},
        settings_repo::SettingsRepo,
        task_repo::TaskQuery,
    },
};

use super::{
    library::{self, Library},
    nas_oauth, online, playlists,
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

/// `/music` 入口探测。官方 App 的 FN ID 模式可能先确认入口是否可达；
/// 真正的协议请求仍然走 `/music/api/v1/**`。
#[route(GET "/music")]
pub async fn music_entry(cx: &Cx) -> Result<Html<String>> {
    let _ = cx;
    music_entry_html()
}

#[route(GET "/music/")]
pub async fn music_entry_slash(cx: &Cx) -> Result<Html<String>> {
    let _ = cx;
    music_entry_html()
}

fn music_entry_html() -> Result<Html<String>> {
    Ok(Html(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Flux Music</title></head><body style="margin:0;min-height:100vh;display:grid;place-items:center;background:#f1f4ef;color:#23302a;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Microsoft YaHei',sans-serif"><div style="text-align:center;padding:32px"><div style="width:58px;height:58px;margin:0 auto 14px;border-radius:18px;display:grid;place-items:center;background:#2f6b4f;color:#fff;font-size:28px">♫</div><h1 style="margin:0 0 8px;font-size:20px">Flux Music</h1><p style="margin:0;color:#5c6a62;font-size:13px;line-height:1.7">/music 兼容入口已由 Flux 接管。<br>手机「飞牛音乐」App 可使用 FN ID 连接；桌面播放器请访问 3080 端口。</p></div></body></html>"#
            .to_string(),
    ))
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

/// 数据库里的兼容层用户 VO。
fn saved_user_vo(user: &FnUser) -> Value {
    json!({
        "guid": user.guid,
        "name": user.name,
        "role": user.role,
        "isBanned": false,
        "bannedUntil": Value::Null,
        "createdAt": epoch_millis(&user.created_at),
        "updatedAt": epoch_millis(&user.updated_at),
        "lastAccessedAt": epoch_millis(&user.updated_at),
        "trimNasUserId": user.trim_nas_user_id,
        "trimNasUsername": user.trim_nas_username,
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
        "publicUrl": config.fn_music_server.public_url(),
        "mediasrvVersion": "",
        "capabilities": {
            "sharedLibrary": true,
            "playlist": true,
            "favorite": true,
            "playHistory": true,
            "folderView": true,
            "lyric": true,
            "cloudScraper": false,
            "transcode": state.transcode.available(),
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
    let (user_guid, user_name, role) = if username.eq_ignore_ascii_case(&config.auth.username)
        && session::verify_password(&config.auth, &password)
    {
        (
            session::local_user_guid(&config.auth.username),
            config.auth.username.clone(),
            "admin".to_string(),
        )
    } else {
        let Some(user) = session::repo(&state).user_by_name(&username).await? else {
            return Ok(fail(
                StatusCode::UNAUTHORIZED,
                crate::fn_music_api::protocol::CODE_UNAUTHORIZED,
                "账号或密码错误",
            ));
        };
        if !session::verify_user_password(&user.password, &password) {
            return Ok(fail(
                StatusCode::UNAUTHORIZED,
                crate::fn_music_api::protocol::CODE_UNAUTHORIZED,
                "账号或密码错误",
            ));
        }
        (user.guid, user.name, user.role)
    };
    let session =
        session::create_session(&state, &user_guid, &user_name, &role, &device_id, "local").await?;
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
    let repo = session::repo(&state);
    let (user_guid, user_name, role) = if user.user_name.eq_ignore_ascii_case(&config.auth.username)
    {
        (
            session::local_user_guid(&config.auth.username),
            config.auth.username.clone(),
            "admin".to_string(),
        )
    } else {
        let existing = repo
            .user_by_nas(&user.user_id, &user.user_name)
            .await?
            .or(repo.user_by_name(&user.user_name).await?);
        let saved = if let Some(mut existing) = existing {
            existing.trim_nas_user_id = Some(user.user_id.clone());
            existing.trim_nas_username = Some(user.user_name.clone());
            existing.updated_at = crate::storage::db::now_string();
            repo.upsert_user(&existing).await?
        } else {
            let mut created = FnUser::new(&user.user_name, "", "member");
            created.trim_nas_user_id = Some(user.user_id.clone());
            created.trim_nas_username = Some(user.user_name.clone());
            repo.upsert_user(&created).await?
        };
        (saved.guid, saved.name, saved.role)
    };
    let session =
        session::create_session(&state, &user_guid, &user_name, &role, &device_id, "nas").await?;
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
        Ok(session) => {
            let saved = session::repo(&state)
                .user_by_guid(&session.user_guid)
                .await
                .ok()
                .flatten();
            Ok(ok(saved
                .as_ref()
                .map(saved_user_vo)
                .unwrap_or_else(|| user_vo(&session))))
        }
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
    let mut items = vec![user_vo(&admin)];
    let users = session::repo(&state).list_users().await?;
    items.extend(users.iter().map(saved_user_vo));
    Ok(ok(json!(items)))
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
    let name = query.get("name").unwrap_or_default().to_string();
    let config = state.config.snapshot();
    let repo = session::repo(&state);
    let exists = guid == session::local_user_guid(&config.auth.username)
        || (!name.trim().is_empty() && name.eq_ignore_ascii_case(&config.auth.username))
        || repo.user_by_guid(&guid).await?.is_some()
        || (!name.trim().is_empty() && repo.user_by_name(&name).await?.is_some());
    Ok(ok(json!({ "exists": exists })))
}

/// `POST /api/v1/user/create`：新增兼容层用户。
#[route(POST "/api/v1/user/create")]
async fn user_create(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    if let Err(response) = session::require_admin(&session) {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let name = {
        let value = str_field(&payload, "name");
        if value.is_empty() {
            str_field(&payload, "username")
        } else {
            value
        }
    };
    if name.trim().is_empty() {
        return Ok(bad_request("用户名不能为空"));
    }
    let config = state.config.snapshot();
    if name.eq_ignore_ascii_case(&config.auth.username) {
        return Ok(bad_request("该用户名是管理员账号，不能重复新增"));
    }
    let repo = session::repo(&state);
    if repo.user_by_name(&name).await?.is_some() {
        return Ok(bad_request("用户名已存在"));
    }
    let password = {
        let value = str_field(&payload, "password");
        if value.is_empty() {
            str_field(&payload, "passwordHash")
        } else {
            value
        }
    };
    let nas_user_id = str_field(&payload, "trimNasUserId");
    let nas_username = str_field(&payload, "trimNasUsername");
    if password.is_empty() && nas_user_id.is_empty() && nas_username.is_empty() {
        return Ok(bad_request("请填写密码，或填写飞牛用户绑定信息"));
    }
    if !password.is_empty() {
        if let Some(problem) = crate::config::app_config::AuthConfig::password_problem(&password) {
            return Ok(bad_request(&problem));
        }
    }
    let role = {
        let value = str_field(&payload, "role");
        if value.eq_ignore_ascii_case("admin") {
            "admin"
        } else {
            "member"
        }
    };
    let mut user = FnUser::new(&name, &password, role);
    user.trim_nas_user_id = (!nas_user_id.is_empty()).then_some(nas_user_id);
    user.trim_nas_username = (!nas_username.is_empty()).then_some(nas_username);
    match repo.upsert_user(&user).await {
        Ok(saved) => Ok(ok(saved_user_vo(&saved))),
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/user/edit`：编辑兼容层用户。
#[route(POST "/api/v1/user/edit")]
async fn user_edit(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    if let Err(response) = session::require_admin(&session) {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let guid = {
        let value = str_field(&payload, "guid");
        if value.is_empty() {
            str_field(&payload, "userGuid")
        } else {
            value
        }
    };
    let repo = session::repo(&state);
    let Some(mut user) = repo.user_by_guid(&guid).await? else {
        return Ok(not_found("用户不存在"));
    };
    let config = state.config.snapshot();
    let name = str_field(&payload, "name");
    if !name.is_empty() && !name.eq_ignore_ascii_case(&config.auth.username) {
        if repo.user_by_name(&name).await?.is_some() && !name.eq_ignore_ascii_case(&user.name) {
            return Ok(bad_request("用户名已存在"));
        }
        user.name = name;
    }
    let password = {
        let value = str_field(&payload, "password");
        if value.is_empty() {
            str_field(&payload, "passwordHash")
        } else {
            value
        }
    };
    if !password.is_empty() {
        if let Some(problem) = crate::config::app_config::AuthConfig::password_problem(&password) {
            return Ok(bad_request(&problem));
        }
        user.password = password;
    }
    let role = str_field(&payload, "role");
    if !role.is_empty() {
        user.role = if role.eq_ignore_ascii_case("admin") {
            "admin".to_string()
        } else {
            "member".to_string()
        };
    }
    let nas_user_id = str_field(&payload, "trimNasUserId");
    let nas_username = str_field(&payload, "trimNasUsername");
    if !nas_user_id.is_empty() {
        user.trim_nas_user_id = Some(nas_user_id);
    }
    if !nas_username.is_empty() {
        user.trim_nas_username = Some(nas_username);
    }
    user.updated_at = crate::storage::db::now_string();
    match repo.upsert_user(&user).await {
        Ok(saved) => {
            repo.delete_user_sessions(&saved.guid).await?;
            Ok(ok(saved_user_vo(&saved)))
        }
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/user/delete`：删除兼容层用户。
#[route(POST "/api/v1/user/delete")]
async fn user_delete(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    if let Err(response) = session::require_admin(&session) {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let guid = {
        let value = str_field(&payload, "guid");
        if value.is_empty() {
            str_field(&payload, "userGuid")
        } else {
            value
        }
    };
    let config = state.config.snapshot();
    if guid == session::local_user_guid(&config.auth.username) {
        return Ok(bad_request("不能删除配置文件里的管理员账号"));
    }
    match session::repo(&state).delete_user(&guid).await {
        Ok(true) => Ok(ok(Value::Null)),
        Ok(false) => Ok(not_found("用户不存在")),
        Err(error) => Ok(server_error(&error.user_message())),
    }
}

/// `POST /api/v1/user/passwd-change`：修改本机登录密码。
#[route(POST "/api/v1/user/passwd-change")]
async fn user_passwd_change(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let payload = read_json(body).await?;
    let password = str_field(&payload, "password");
    if let Some(problem) = crate::config::app_config::AuthConfig::password_problem(&password) {
        return Ok(bad_request(&problem));
    }
    let config = state.config.snapshot();
    if session.user_guid == session::local_user_guid(&config.auth.username) {
        let mut next = config;
        next.auth.password = password;
        if let Err(error) = state.config.replace(next) {
            return Ok(server_error(&error.user_message()));
        }
        return Ok(ok(Value::Null));
    }
    let repo = session::repo(&state);
    let Some(mut user) = repo.user_by_guid(&session.user_guid).await? else {
        return Ok(not_found("用户不存在"));
    };
    user.password = password;
    user.updated_at = crate::storage::db::now_string();
    repo.upsert_user(&user).await?;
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
    let mut entries = playlists::local_entries(&library, &playlist);
    if entries.is_empty() && !playlists::allows_empty(&playlist) {
        return Ok(not_found("歌单不存在或还没有已下载的歌曲"));
    }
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
        None => {
            if let Some(track) = online::lookup(&target) {
                let mut value = online::track_vo(&track, &target);
                if let Some(map) = value.as_object_mut() {
                    map.insert(
                        "songKey".to_string(),
                        json!(format!("{}:{}", track.platform.key(), track.id)),
                    );
                    map.insert("quality".to_string(), json!("high"));
                    map.insert("source".to_string(), json!(track.platform.key()));
                }
                return Ok(ok(value));
            }
            Ok(not_found("曲目不存在"))
        }
    }
}

/// `GET /api/v1/lyric/list`：读取下载时写入的 `.lrc` 或音频内嵌歌词。
#[route(GET "/api/v1/lyric/list")]
async fn lyric_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let track_guid = query
        .get("trackGUID")
        .or_else(|| query.get("trackGuid"))
        .or_else(|| query.get("track_guid"))
        .or_else(|| query.get("guid"))
        .unwrap_or_default()
        .to_string();
    if let Some(track) = online::lookup(&track_guid) {
        let lyric = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            state.providers.get_lyric(&track),
        )
        .await
        .ok()
        .and_then(|result| result.ok())
        .filter(|lyric| !lyric.is_empty())
        .map(|lyric| lyric.merged_lrc());
        let Some(content) = lyric else {
            return Ok(ok(json!({ "list": [], "preferred": Value::Null })));
        };
        let lyric_guid = super::protocol::md5_hex(&format!("lyric:online:{}", track_guid));
        let is_lrc = content.contains('[') && content.contains(']');
        return Ok(ok(json!({
            "list": [{
                "guid": lyric_guid,
                "trackGUID": track_guid,
                "content": content,
                "isLRC": is_lrc,
                "offset": 0,
            }],
            "preferred": lyric_guid,
        })));
    }
    // 有些客户端会把队列里上一首的 GUID 带过来，但同时带上当前曲名。
    // 曲名/歌手存在时优先按元数据纠正，避免“放 A 显示 B 的歌词”。
    let requested_title = query
        .get_any(&["trackName", "trackTitle", "songName", "title"])
        .map(crate::core::track::normalize_for_match)
        .unwrap_or_default();
    let requested_artist = query
        .get_any(&["artistName", "artist", "singer"])
        .map(crate::core::track::normalize_for_match)
        .unwrap_or_default();
    let by_title = (!requested_title.is_empty())
        .then(|| {
            state.music_index.find_entry_where(|entry| {
                crate::core::track::normalize_for_match(&entry.title) == requested_title
                    && (requested_artist.is_empty()
                        || crate::core::track::normalize_for_match(&entry.artist)
                            == requested_artist)
            })
        })
        .flatten();
    let by_guid = state
        .music_index
        .find_entry_where(|entry| library::track_guid(&entry.path) == track_guid);
    let Some(entry) = by_title.or(by_guid) else {
        return Ok(ok(json!({ "list": [], "preferred": Value::Null })));
    };
    let resolved_guid = library::track_guid(&entry.path);
    let version = lyric_version(&entry.path);
    let lyrics = match state.metadata_cache.lyric_for(&entry.path, &version) {
        Some(cached) => cached,
        None => {
            let cached_entry = entry.clone();
            let text = tokio::task::spawn_blocking(move || read_lyrics(&cached_entry))
                .await
                .ok()
                .flatten();
            state
                .metadata_cache
                .put_lyric_for(&entry.path, &version, text.clone());
            text
        }
    };
    let Some(lyrics) = lyrics else {
        return Ok(ok(json!({ "list": [], "preferred": Value::Null })));
    };
    let lyric_guid = super::protocol::md5_hex(&format!("lyric:{}", entry.path));
    let is_lrc = lyrics.contains('[') && lyrics.contains(']');
    Ok(ok(json!({
        "list": [{
            "guid": lyric_guid,
            // 官方 App 不一定会用 guid 绑定歌词；把 trackGUID 一并返回，
            // 客户端就不会把队列里上一首的歌词错配到当前曲目。
            "trackGUID": resolved_guid,
            "content": lyrics,
            "isLRC": is_lrc,
            "offset": 0,
        }],
        "preferred": lyric_guid,
    })))
}

/// 文件版本：修改时间 + 大小。下载覆盖同名文件后，歌词/封面短缓存自动失效。
fn file_version(path: &str) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "0-0".to_string();
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("{modified}-{}", meta.len())
}

fn lyric_version(path: &str) -> String {
    let audio = file_version(path);
    let sidecar = std::path::Path::new(path).with_extension("lrc");
    format!("{audio}|{}", file_version(&sidecar.to_string_lossy()))
}

/// 读取 `.lrc` 侧车歌词，找不到时回退到音频标签里的歌词。
fn read_lyrics(entry: &crate::storage::music_index_repo::MusicIndexEntry) -> Option<String> {
    if let Some(text) = read_lyrics_sidecar(entry) {
        return Some(text);
    }

    use lofty::{file::TaggedFileExt, tag::ItemKey};
    let path = std::path::Path::new(&entry.path);
    let tagged = lofty::read_from_path(path).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let lyrics = tag.get_string(&ItemKey::Lyrics)?.trim().to_string();
    (!lyrics.is_empty()).then_some(lyrics)
}

/// 只读同名的 `.lrc` 侧车文件，供分页预热和普通歌词请求共用。
fn read_lyrics_sidecar(
    entry: &crate::storage::music_index_repo::MusicIndexEntry,
) -> Option<String> {
    let path = std::path::Path::new(&entry.path);
    for extension in ["lrc", "LRC"] {
        let sidecar = path.with_extension(extension);
        if let Ok(bytes) = std::fs::read(&sidecar) {
            let text = String::from_utf8_lossy(&bytes).trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// `GET /api/v1/search/track`：搜索曲目。
#[route(GET "/api/v1/search/track")]
async fn search_track(cx: &Cx) -> Result<Response> {
    search_track_impl(cx).await
}

async fn search_track_impl(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query
        .get_any(&[
            "q",
            "keyword",
            "key",
            "searchKey",
            "search_key",
            "term",
            "name",
            "query",
        ])
        .unwrap_or_default()
        .trim()
        .to_string();
    let paging = Paging::from_query(&query);
    search_track_page(&state, &keyword, paging).await
}

/// 官方移动端历史上存在 POST 搜索的版本。GET 和 POST 共用同一套索引分页，
/// 避免客户端换方法后直接 405。
#[route(POST "/api/v1/search/track")]
async fn search_track_post(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await.unwrap_or_else(|_| json!({}));
    let keyword = [
        "q",
        "keyword",
        "key",
        "searchKey",
        "search_key",
        "term",
        "query",
    ]
    .iter()
    .find_map(|key| {
        let value = str_field(&payload, key);
        (!value.trim().is_empty()).then_some(value)
    })
    .unwrap_or_default();
    let page = payload
        .get("page")
        .and_then(Value::as_u64)
        .or_else(|| payload.get("pageNo").and_then(Value::as_u64))
        .unwrap_or(1) as u32;
    let size = payload
        .get("size")
        .and_then(Value::as_u64)
        .or_else(|| payload.get("limit").and_then(Value::as_u64))
        .or_else(|| payload.get("pageSize").and_then(Value::as_u64))
        .unwrap_or(50) as u32;
    search_track_page(
        &state,
        &keyword,
        Paging {
            page: page.max(1),
            size: size.clamp(1, 500),
        },
    )
    .await
}

async fn search_track_page(state: &AppState, keyword: &str, paging: Paging) -> Result<Response> {
    let offset = paging.offset();
    let (total, matched) = state.music_index.count_and_page_where(
        |entry| library::matches_keyword(entry, keyword),
        offset,
        paging.size as usize,
    );
    if total == 0 {
        let items = online_search_items(state, keyword, paging.page, paging.size).await;
        let has_more = items.len() >= paging.size as usize && !items.is_empty();
        return Ok(ok(json!({
            "items": items.clone(),
            "list": items,
            "total": paging.offset() + items.len(),
            "sort": "relevance,desc",
            "hasMore": has_more,
        })));
    }
    let items = matched
        .iter()
        .map(|entry| {
            let mut value = library::track_vo(entry, false);
            if let Some(map) = value.as_object_mut() {
                map.insert("score".to_string(), json!(1.0));
            }
            value
        })
        .collect::<Vec<Value>>();
    Ok(ok(json!({
        "items": items.clone(),
        "list": items,
        "total": total,
        "sort": "relevance,desc",
        "hasMore": offset + matched.len() < total,
    })))
}

/// 在线搜索结果转成官方 VO。只在本地索引没有命中时使用，避免本地歌与
/// 在线歌重复出现在结果列表里。
async fn online_search_items(state: &AppState, keyword: &str, page: u32, limit: u32) -> Vec<Value> {
    let tracks = online::search(state, keyword, page, limit).await;
    online_vo_items(&tracks)
}

async fn online_suggest_items(state: &AppState, keyword: &str, limit: u32) -> Vec<Value> {
    let tracks = online::search_suggest(state, keyword, limit).await;
    online_vo_items(&tracks)
}

fn online_vo_items(tracks: &[crate::core::Track]) -> Vec<Value> {
    tracks
        .iter()
        .map(|track| {
            let guid = online::remember(track);
            let mut value = online::track_vo(track, &guid);
            if let Some(map) = value.as_object_mut() {
                map.insert("score".to_string(), json!(1.0));
            }
            value
        })
        .collect()
}

/// `GET /api/v1/search/album`：搜索专辑。
#[route(GET "/api/v1/search/album")]
async fn search_album(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query
        .get_any(&[
            "q",
            "keyword",
            "key",
            "searchKey",
            "search_key",
            "term",
            "name",
            "query",
        ])
        .unwrap_or_default()
        .trim()
        .to_string();
    let library = Library::load(&state);
    let items = library
        .albums()
        .iter()
        .filter(|album| album.name.to_lowercase().contains(&keyword.to_lowercase()))
        .map(|album| library::album_vo(&album.name, &album.entries))
        .collect::<Vec<Value>>();
    Ok(ok(
        json!({ "items": items.clone(), "list": items, "total": items.len() }),
    ))
}

/// `GET /api/v1/search/artist`：搜索艺术家。
#[route(GET "/api/v1/search/artist")]
async fn search_artist(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query
        .get_any(&[
            "q",
            "keyword",
            "key",
            "searchKey",
            "search_key",
            "term",
            "name",
            "query",
        ])
        .unwrap_or_default()
        .trim()
        .to_string();
    let library = Library::load(&state);
    let items = library
        .artists()
        .iter()
        .filter(|artist| artist.name.to_lowercase().contains(&keyword.to_lowercase()))
        .map(|artist| library::artist_vo(&artist.name))
        .collect::<Vec<Value>>();
    Ok(ok(
        json!({ "items": items.clone(), "list": items, "total": items.len() }),
    ))
}

/// `GET /api/v1/search/playlist`：搜索歌单。
#[route(GET "/api/v1/search/playlist")]
async fn search_playlist(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query
        .get_any(&[
            "q",
            "keyword",
            "key",
            "searchKey",
            "search_key",
            "term",
            "name",
            "query",
        ])
        .unwrap_or_default()
        .trim()
        .to_string();
    let library = Library::load(&state);
    let items = playlists::list_local(&state)
        .await?
        .iter()
        .filter(|playlist| {
            playlist
                .name
                .to_lowercase()
                .contains(&keyword.to_lowercase())
        })
        .filter_map(|playlist| playlists::local_vo(&library, playlist))
        .collect::<Vec<Value>>();
    Ok(ok(
        json!({ "items": items.clone(), "list": items, "total": items.len() }),
    ))
}

/// `GET /api/v1/search/suggest`：搜索建议。
#[route(GET "/api/v1/search/suggest")]
async fn search_suggest(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let keyword = query
        .get_any(&[
            "q",
            "keyword",
            "key",
            "searchKey",
            "search_key",
            "term",
            "name",
            "query",
        ])
        .unwrap_or_default()
        .trim()
        .to_string();
    let library = Library::load(&state);

    let mut track_total = library
        .entries
        .iter()
        .filter(|entry| library::matches_keyword(entry, &keyword))
        .count();
    let mut tracks = library
        .entries
        .iter()
        .filter(|entry| library::matches_keyword(entry, &keyword))
        .take(10)
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    if track_total == 0 {
        tracks = online_suggest_items(&state, &keyword, 10).await;
        track_total = tracks.len();
    }
    let album_total = library
        .albums()
        .iter()
        .filter(|album| album.name.to_lowercase().contains(&keyword.to_lowercase()))
        .count();
    let albums = library
        .albums()
        .iter()
        .filter(|album| album.name.to_lowercase().contains(&keyword.to_lowercase()))
        .take(10)
        .map(|album| library::album_vo(&album.name, &album.entries))
        .collect::<Vec<Value>>();
    let artist_total = library
        .artists()
        .iter()
        .filter(|artist| artist.name.to_lowercase().contains(&keyword.to_lowercase()))
        .count();
    let artists = library
        .artists()
        .iter()
        .filter(|artist| artist.name.to_lowercase().contains(&keyword.to_lowercase()))
        .take(10)
        .map(|artist| library::artist_vo(&artist.name))
        .collect::<Vec<Value>>();
    let local_playlists = playlists::list_local(&state).await?;
    let matched_playlists = local_playlists
        .iter()
        .filter(|playlist| {
            playlist
                .name
                .to_lowercase()
                .contains(&keyword.to_lowercase())
        })
        .collect::<Vec<_>>();
    let playlist_items_all = matched_playlists
        .iter()
        .filter_map(|playlist| playlists::local_vo(&library, playlist))
        .collect::<Vec<Value>>();
    let playlist_total = playlist_items_all.len();
    let playlist_items = playlist_items_all
        .into_iter()
        .take(10)
        .collect::<Vec<Value>>();

    Ok(ok(json!({
        "track": { "total": track_total, "list": tracks.clone(), "items": tracks, "hasMore": track_total > 10 },
        "album": { "total": album_total, "list": albums.clone(), "items": albums, "hasMore": album_total > 10 },
        "artist": { "total": artist_total, "list": artists.clone(), "items": artists, "hasMore": artist_total > 10 },
        "playlist": { "total": playlist_total, "list": playlist_items.clone(), "items": playlist_items, "hasMore": playlist_total > 10 },
    })))
}

/// `POST /api/v1/search/index/rebuild`：官方客户端在搜索索引为空时会调用。
/// 立即返回，后台重扫音乐库；避免客户端因为 404 把搜索页卡死。
#[route(POST "/api/v1/search/index/rebuild")]
async fn search_index_rebuild(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let session = match require_session(cx, &state).await {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    if let Err(response) = session::require_admin(&session) {
        return Ok(response);
    }
    let Some(paths) = state.config.resolved_paths().ok() else {
        return Ok(bad_request("音乐库目录尚未配置"));
    };
    let root = paths.download_root;
    if !root.is_dir() {
        return Ok(bad_request("音乐库目录不存在"));
    }
    let index = state.music_index.clone();
    tokio::spawn(async move {
        match index.rebuild(&root).await {
            Ok(report) => tracing::info!(
                scanned = report.scanned,
                indexed = report.indexed,
                "官方客户端请求重建搜索索引完成"
            ),
            Err(error) => tracing::warn!(%error, "官方客户端请求重建搜索索引失败"),
        }
    });
    Ok(ok(Value::Null))
}

/// `GET /api/v1/search/index/status`：排查搜索问题时返回当前索引状态。
#[route(GET "/api/v1/search/index/status")]
async fn search_index_status(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    Ok(ok(json!({
        "indexed": state.music_index.count(),
        "empty": state.music_index.is_empty(),
    })))
}

/// 官方 App、桌面端和第三方客户端对搜索路径的命名不完全一致。
/// 全部落到同一个本地索引搜索，避免 `/search/songs` 直接 404。
#[route(GET "/api/v1/search/tracks")]
async fn search_tracks_alias(cx: &Cx) -> Result<Response> {
    search_track_impl(cx).await
}

#[route(GET "/api/v1/search/song")]
async fn search_song_alias(cx: &Cx) -> Result<Response> {
    search_track_impl(cx).await
}

#[route(GET "/api/v1/search")]
async fn search_all_alias(cx: &Cx) -> Result<Response> {
    search_track_impl(cx).await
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
    let library = Library::load(&state);
    let items = playlists::list_local(&state)
        .await?
        .iter()
        .filter_map(|playlist| playlists::local_vo(&library, playlist))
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
    let library = Library::load(&state);
    match playlists::find(&state, &target).await? {
        Some(playlist) => match playlists::local_vo(&library, &playlist) {
            Some(value) => Ok(ok(value)),
            None => Ok(not_found("歌单不存在或还没有已下载的歌曲")),
        },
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
    let library = Library::load(&state);
    let mut items = Vec::new();
    for target in targets {
        if let Some(playlist) = playlists::find(&state, &target).await? {
            if let Some(value) = playlists::local_vo(&library, &playlist) {
                items.push(value);
            }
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
    let library = Library::load(&state);
    let count = match playlists::find(&state, &target).await? {
        Some(playlist) => playlists::local_entries(&library, &playlist).len(),
        None => 0,
    };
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
    // 媒体地址会被手机端的原生播放器直接请求，部分客户端不会带 Cookie；
    // 曲目 GUID 本身来自已鉴权的列表接口，这里允许仅凭 GUID 出流。
    let query = QueryMap::from_cx(cx);
    let target = query.get("guid").unwrap_or_default().to_string();
    let Some(entry) = state
        .music_index
        .find_entry_where(|entry| library::track_guid(&entry.path) == target)
    else {
        if let Some(track) = online::lookup(&target) {
            return online_track_stream(cx, &state, &target, track).await;
        }
        return Ok(not_found("曲目不存在"));
    };
    let path = std::path::PathBuf::from(&entry.path);
    crate::playback::file_stream::stream_audio_file_cached(
        cx,
        &path,
        &entry.ext,
        "private, max-age=3600",
        "音频",
        Some(state.local_cache.as_ref()),
        true,
        true,
    )
    .await
}

/// 在线曲目出流。首次播放时向音乐平台解析地址并建立播放票据；后续同一
/// GUID 的 Range 请求直接复用票据，避免每个分片都重新解析一次。
async fn online_track_stream(
    cx: &Cx,
    state: &AppState,
    guid: &str,
    track: crate::core::Track,
) -> Result<Response> {
    if let Some(ticket_id) = online::ticket(guid) {
        match serve_online_ticket(cx, state, &ticket_id).await {
            Ok(response) => return Ok(response),
            Err(error) => {
                tracing::warn!(%error, "在线曲目播放票据失效，重新解析");
            }
        }
    }
    let ticket = state
        .playback
        .create(&state.providers, track, crate::core::Quality::High, None)
        .await?;
    online::remember_ticket(guid, &ticket.id);
    serve_online_ticket(cx, state, &ticket.id).await
}

async fn serve_online_ticket(cx: &Cx, state: &AppState, ticket_id: &str) -> Result<Response> {
    if let Some(key) = ticket_id.strip_prefix("cache-") {
        if let Some(cached) = state.playback.cached(key) {
            return crate::playback::file_stream::stream_audio_file(
                cx,
                &cached.path,
                &cached.ext,
                "private, max-age=3600",
                "音频",
            )
            .await;
        }
        return Ok(not_found("音频缓存不存在"));
    }
    crate::ui::player::proxy_playback_session(cx, ticket_id).await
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
    let Some(entry) = state
        .music_index
        .find_entry_where(|entry| library::track_guid(&entry.path) == target)
    else {
        if let Some(track) = online::lookup(&target) {
            return Ok(ok(json!({
                "path": "",
                "extension": "mp3",
                "format": "mp3",
                "size": 0,
                "sampleRate": 0,
                "bitDepth": 0,
                "bitrate": 320,
                "channel": 2,
                "channels": 2,
                "codec": "mp3",
                "duration": track.duration_secs,
            })));
        }
        return Ok(not_found("曲目不存在"));
    };
    let mut value = library::audio_spec(&entry);
    if let Some(map) = value.as_object_mut() {
        map.insert("duration".to_string(), json!(entry.duration_secs));
    }
    Ok(ok(value))
}

/// 取请求 URI 中 `/api/v1/` 之前的前缀（`/music`、`/flux-music` 或空）。
fn api_prefix(path: &str) -> &str {
    path.split_once("/api/v1/")
        .map(|(prefix, _)| prefix)
        .unwrap_or("")
}

/// `GET /api/v1/track/hls/{guid}/{filename}`：HLS 入口。
///
/// 官方 App 在「标准音质」下请求服务端转码：先拿 `preset.m3u8`，随后拉
/// `init.mp4` 与 `000NN.m4s`。没有转码会话时保留旧行为：`.m3u8` 返回一个
/// 指向原始音频的播放列表，其它文件名直接返回音频内容。
#[route(GET "/api/v1/track/hls/{guid}/{filename}")]
async fn track_hls(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let target = guid(cx).to_string();
    let name = filename(cx).to_string();
    let Some(entry) = state
        .music_index
        .find_entry_where(|entry| library::track_guid(&entry.path) == target)
    else {
        if let Some(track) = online::lookup(&target) {
            if name.ends_with(".m3u8") {
                let request_path = original_uri(cx).path().to_string();
                let prefix = api_prefix(&request_path);
                let playlist = format!(
                    "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3600\n#EXTINF:3600.0,\n{prefix}/api/v1/track/stream?guid={target}\n#EXT-X-ENDLIST\n"
                );
                return Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/vnd.apple.mpegurl")
                    .header("cache-control", "no-store")
                    .body(Body::from(playlist))
                    .map_err(|error| AppError::internal(format!("构建播放列表失败：{error}")))?);
            }
            return online_track_stream(cx, &state, &target, track).await;
        }
        return Ok(not_found("曲目不存在"));
    };
    let path = std::path::PathBuf::from(&entry.path);

    if name.ends_with(".m3u8") {
        if let Some(playlist) = state.transcode.playlist(&target) {
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/vnd.apple.mpegurl")
                .header("cache-control", "no-store")
                .body(Body::from(playlist))
                .map_err(|error| AppError::internal(format!("构建播放列表失败：{error}")))?);
        }
        // 兼容层同时挂在 `/api`、`/music` 与 `/flux-music` 下，播放列表里的
        // 地址必须保留调用方使用的前缀，否则官方 App 在 `/music` 下会请求
        // 到错误路径。
        let request_path = original_uri(cx).path().to_string();
        let prefix = api_prefix(&request_path);
        let playlist = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3600\n#EXTINF:3600.0,\n{prefix}/api/v1/track/stream?guid={target}\n#EXT-X-ENDLIST\n"
        );
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/vnd.apple.mpegurl")
            .body(Body::from(playlist))
            .map_err(|error| AppError::internal(format!("构建播放列表失败：{error}")))?);
    }

    if name.starts_with("tail-") && name.ends_with(".m4s") {
        if let Some(index) = name
            .strip_prefix("tail-")
            .and_then(|value| value.strip_suffix(".m4s"))
            .and_then(|value| value.parse::<usize>().ok())
        {
            if let Some(bytes) = state.transcode.tail_segment(&target, index).await {
                return hls_media_response(bytes);
            }
        }
        return Ok(not_found("转码尾片尚未生成"));
    }

    if name == "init.mp4" || name.ends_with(".m4s") {
        if let Some(path) = state.transcode.wait_for_file(&target, &name).await {
            let bytes = tokio::fs::read(&path)
                .await
                .map_err(|error| AppError::internal(format!("读取转码分片失败：{error}")))?;
            return hls_media_response(bytes);
        }
        if let Some(index) = name
            .strip_suffix(".m4s")
            .and_then(|value| value.parse::<usize>().ok())
        {
            if let Some(bytes) = state.transcode.tail_segment(&target, index).await {
                return hls_media_response(bytes);
            }
        }
        return Ok(not_found("转码分片尚未生成"));
    }

    crate::playback::file_stream::stream_audio_file_cached(
        cx,
        &path,
        &entry.ext,
        "private, max-age=3600",
        "音频",
        Some(state.local_cache.as_ref()),
        true,
        true,
    )
    .await
}

fn hls_media_response(bytes: Vec<u8>) -> Result<Response> {
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "video/mp4")
        .header("cache-control", "private, max-age=3600")
        .body(Body::from(bytes))
        .map_err(|error| AppError::internal(format!("构建转码分片响应失败：{error}")))?)
}

/// `GET /api/v1/static/cover`：封面。优先读取下载时写入的 `cover.jpg`、
/// 同目录封面图或音频内嵌封面；本地都没有时按歌名+歌手从公开曲库补一张，
/// 仍然失败才返回占位图。
#[route(GET "/api/v1/static/cover")]
async fn static_cover(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    // 封面图片在手机端可能由独立的图片加载器请求，不保证携带登录 Cookie。
    let cover_id = QueryMap::from_cx(cx)
        .get("coverId")
        .unwrap_or_default()
        .to_string();
    let entry = state
        .music_index
        .find_entry_where(|entry| library::track_guid(&entry.path) == cover_id);
    let image = match entry {
        Some(entry) => {
            let version = file_version(&entry.path);
            if let Some(Some(cached)) = state.metadata_cache.cover_for(&entry.path, &version) {
                Some((cached.bytes.as_ref().clone(), cached.content_type))
            } else {
                let local = {
                    let cached_entry = entry.clone();
                    tokio::task::spawn_blocking(move || read_cover(&cached_entry))
                        .await
                        .ok()
                        .and_then(|result| result.ok())
                        .flatten()
                };
                if let Some(local) = local {
                    state
                        .metadata_cache
                        .put_cover_for(&entry.path, &version, Some(local.clone()));
                    Some(local)
                } else {
                    // 本地没有内嵌封面，也没有 cover.jpg：按“歌名 + 歌手”
                    // 从公开曲库补一张，下载后缓存到 data/cover-cache。
                    let data_dir =
                        std::path::PathBuf::from(&state.config.snapshot().paths.data_dir);
                    let remote = super::cover::online_cover(&entry, &data_dir).await;
                    state
                        .metadata_cache
                        .put_cover_for(&entry.path, &version, remote.clone());
                    remote
                }
            }
        }
        None => {
            if let Some(track) = online::lookup(&cover_id) {
                if let Some(url) = track.cover_url.as_deref() {
                    super::cover::fetch_remote_cover(url).await
                } else {
                    None
                }
            } else {
                None
            }
        }
    };
    let (bytes, content_type) = image.unwrap_or_else(|| (placeholder_png(), "image/png"));
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", content_type)
        .header("cache-control", "private, max-age=3600")
        .body(Body::from(bytes))
        .map_err(|error| AppError::internal(format!("构建封面响应失败：{error}")))?)
}

/// 读取一首歌的封面图片与 MIME 类型。
fn read_cover(
    entry: &crate::storage::music_index_repo::MusicIndexEntry,
) -> std::io::Result<Option<(Vec<u8>, &'static str)>> {
    if let Some(image) = read_cover_sidecar(entry) {
        return Ok(Some(image));
    }

    let path = std::path::Path::new(&entry.path);
    use lofty::file::TaggedFileExt;
    let Ok(tagged) = lofty::read_from_path(path) else {
        return Ok(None);
    };
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return Ok(None);
    };
    let Some(picture) = tag.pictures().first() else {
        return Ok(None);
    };
    let bytes = picture.data().to_vec();
    if bytes.is_empty() {
        return Ok(None);
    }
    let content_type = image_content_type(&bytes);
    Ok(Some((bytes, content_type)))
}

/// 专辑目录里的封面文件；只做一次短读，不打开音频文件。
///
/// 先按常见文件名排序（cover / folder / front / album），都没有时如果目录
/// 里恰好只有一张图片，也把它当作封面。这样可以兼容一些下载器写出的
/// `AlbumArt.jpg`、`01.jpg` 之类命名，同时避免在多图目录里乱选。
fn read_cover_sidecar(
    entry: &crate::storage::music_index_repo::MusicIndexEntry,
) -> Option<(Vec<u8>, &'static str)> {
    let path = std::path::Path::new(&entry.path);
    let directory = path.parent()?;
    let entries = std::fs::read_dir(directory).ok()?;
    let mut preferred = Vec::new();
    let mut other_images = Vec::new();
    for item in entries.flatten() {
        let path = item.path();
        let Ok(metadata) = item.metadata() else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 10 * 1024 * 1024 {
            continue;
        }
        let name = item.file_name().to_string_lossy().to_ascii_lowercase();
        if let Some(rank) = cover_sidecar_rank(&name) {
            preferred.push((rank, path));
        } else if is_image_extension(&name) {
            other_images.push(path);
        }
    }
    preferred.sort_by_key(|(rank, _)| *rank);
    for (_, path) in preferred {
        if let Some(image) = read_cover_file(&path) {
            return Some(image);
        }
    }
    if other_images.len() == 1 {
        return read_cover_file(&other_images[0]);
    }
    None
}

fn cover_sidecar_rank(name: &str) -> Option<u8> {
    let rank = match name {
        "cover.jpg" | "cover.jpeg" => 0,
        "cover.png" => 1,
        "cover.webp" => 2,
        "folder.jpg" | "folder.jpeg" => 3,
        "folder.png" => 4,
        "front.jpg" | "front.jpeg" => 5,
        "front.png" => 6,
        "album.jpg" | "album.jpeg" => 7,
        "album.png" => 8,
        "albumart.jpg" | "albumart.jpeg" => 9,
        "albumart.png" => 10,
        "poster.jpg" | "poster.jpeg" => 11,
        "poster.png" => 12,
        _ => return None,
    };
    Some(rank)
}

fn is_image_extension(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        })
        .unwrap_or(false)
}

fn read_cover_file(path: &std::path::Path) -> Option<(Vec<u8>, &'static str)> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let content_type = image_content_type(&bytes);
    Some((bytes, content_type))
}

fn image_content_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

/// 当前分页的封面 / 歌词预热。只读同目录侧车文件，不打开音频本体，
/// 避免为了几十个封面把远程挂载上的大文件逐个读一遍。
/// 无封面时返回一张带 Flux Music 标识的占位图，避免手机播放页背景完全空白。
fn placeholder_png() -> Vec<u8> {
    include_bytes!("cover-placeholder.png").to_vec()
}

/// `POST /api/v1/track/transcode`：创建官方 App 的服务端转码会话。
#[route(POST "/api/v1/track/transcode")]
async fn track_transcode(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let target = str_field(&payload, "trackGUID");
    let target = if target.is_empty() {
        str_field(&payload, "guid")
    } else {
        target
    };
    let target = if target.is_empty() {
        query_guid(cx)
    } else {
        target
    };
    if target.is_empty() {
        return Ok(bad_request("缺少曲目 GUID"));
    }
    if online::is_online(&target) {
        // 在线曲目直接由 `/track/stream` 代理平台音频；这里不启动本地
        // 转码会话，返回 ready 让 App 走 HLS 回落播放列表。
        return Ok(ok(json!({ "status": "ready", "errno": 0, "errmsg": "" })));
    }
    let Some(entry) = state
        .music_index
        .find_entry_where(|entry| library::track_guid(&entry.path) == target)
    else {
        return Ok(not_found("曲目不存在"));
    };
    let source = std::path::PathBuf::from(&entry.path);
    // 官方 App 的「原始/无损」档位可能绕过转码直接取 /track/stream，也可能
    // 仍先调用这里。只要请求明确要求源文件，就直接返回 ready，让后续
    // preset.m3u8 回落到原始流，避免把无损源又压成 320k。
    let wants_source = crate::fn_music_api::transcode::requests_source_quality(&payload);
    if wants_source {
        tracing::info!(title = %entry.title, "客户端请求原始音质，直接播放源文件");
        return Ok(ok(json!({ "status": "ready", "errno": 0, "errmsg": "" })));
    }
    // MP3/AAC/OGG 这类低码率有损源直接播放原文件，避免 128k 二次转码把
    // 原本就不宽裕的音质再削一层；FLAC/APE/WAV 等大文件才走 HLS 转码。
    if !crate::fn_music_api::transcode::should_transcode(&entry) {
        tracing::info!(title = %entry.title, "有损源文件直接播放，跳过服务端转码");
        return Ok(ok(json!({ "status": "ready", "errno": 0, "errmsg": "" })));
    }
    // 官方 App「标准音质」会走这里，随后请求 preset.m3u8 / init.mp4 / 000NN.m4s。
    // ffmpeg 不存在时保持原有直出行为，不让 App 因为转码不可用而报错。
    if state.transcode.available()
        && state
            .transcode
            .ensure(&target, &source, entry.duration_secs)
            .await
            .is_some()
    {
        return Ok(transcode_ok(json!({
            "guid": target,
            "status": "ready"
        })));
    }
    Ok(ok(json!({ "status": "ready", "errno": 0, "errmsg": "" })))
}

/// `POST /api/v1/track/transcode/heartbeat`：续期转码会话。
#[route(POST "/api/v1/track/transcode/heartbeat")]
async fn track_transcode_heartbeat(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let target = transcode_request_guid(cx, body).await;
    if target.is_empty() {
        return Ok(bad_request("缺少曲目 GUID"));
    }
    state.transcode.heartbeat(&target);
    state.transcode.sweep();
    Ok(transcode_ok(json!({ "guid": target })))
}

/// `POST /api/v1/track/transcode/quit`：App 停止播放，杀掉转码进程。
#[route(POST "/api/v1/track/transcode/quit")]
async fn track_transcode_quit(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    let target = transcode_request_guid(cx, body).await;
    if target.is_empty() {
        return Ok(bad_request("缺少曲目 GUID"));
    }
    state.transcode.quit(&target);
    Ok(transcode_ok(json!({ "guid": target })))
}

/// `GET /api/v1/track/transcode/heartbeat`：部分客户端用 GET 续期。
#[route(GET "/api/v1/track/transcode/heartbeat")]
async fn track_transcode_heartbeat_get(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let target = query_guid(cx);
    if target.is_empty() {
        return Ok(bad_request("缺少曲目 GUID"));
    }
    state.transcode.heartbeat(&target);
    state.transcode.sweep();
    Ok(transcode_ok(json!({ "guid": target })))
}

/// `GET /api/v1/track/transcode/quit`。
#[route(GET "/api/v1/track/transcode/quit")]
async fn track_transcode_quit_get(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let target = query_guid(cx);
    if target.is_empty() {
        return Ok(bad_request("缺少曲目 GUID"));
    }
    state.transcode.quit(&target);
    Ok(transcode_ok(json!({ "guid": target })))
}

fn query_guid(cx: &Cx) -> String {
    let query = QueryMap::from_cx(cx);
    query
        .get("guid")
        .or_else(|| query.get("trackGUID"))
        .unwrap_or_default()
        .to_string()
}

async fn transcode_request_guid(cx: &Cx, body: Body) -> String {
    let payload = read_json(body).await.unwrap_or(Value::Null);
    let value = str_field(&payload, "trackGUID");
    if !value.is_empty() {
        return value;
    }
    let value = str_field(&payload, "guid");
    if !value.is_empty() {
        return value;
    }
    query_guid(cx)
}

fn transcode_ok(data: Value) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json; charset=utf-8")
        .header("cache-control", "no-store")
        .body(Body::from(
            json!({ "code": 0, "msg": "ok", "status": "success", "data": data }).to_string(),
        ))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// 漫游条目。官方客户端的 `current` / `next` 是 `{roamId, track}`，
/// 不是单纯的曲目 GUID；`roamId` 继续用本地曲目 GUID，方便前后切换。
fn roam_item(entry: &crate::storage::music_index_repo::MusicIndexEntry) -> Value {
    json!({
        "roamId": library::track_guid(&entry.path),
        "track": library::track_vo(entry, false),
    })
}

fn random_roam_index(len: usize) -> usize {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() as usize)
        .unwrap_or(0);
    nanos % len.max(1)
}

fn roam_error_if_empty(
    entries: &[crate::storage::music_index_repo::MusicIndexEntry],
) -> Option<Response> {
    if entries.is_empty() {
        Some(ok(json!({
            "current": { "roamId": "", "track": Value::Null },
            "next": Value::Null,
            "total": 0,
        })))
    } else {
        None
    }
}

/// `GET /api/v1/track/roam-start`：随机播放起点。
#[route(GET "/api/v1/track/roam-start")]
async fn track_roam_start(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let library = Library::load(&state);
    let entries = &library.entries;
    if let Some(response) = roam_error_if_empty(entries) {
        return Ok(response);
    }
    let index = random_roam_index(entries.len());
    let next_index = (index + 1) % entries.len();
    Ok(ok(json!({
        "current": roam_item(&entries[index]),
        "next": roam_item(&entries[next_index]),
        "total": entries.len(),
    })))
}

/// `GET /api/v1/track/roam-next`：漫游下一首。
#[route(GET "/api/v1/track/roam-next")]
async fn track_roam_next(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let relative = query
        .get("relativeRoamId")
        .or_else(|| query.get("roamId"))
        .unwrap_or_default();
    let library = Library::load(&state);
    let entries = &library.entries;
    if let Some(response) = roam_error_if_empty(entries) {
        return Ok(response);
    }
    let index = entries
        .iter()
        .position(|entry| library::track_guid(&entry.path) == relative)
        .map(|index| (index + 1) % entries.len())
        .unwrap_or_else(|| random_roam_index(entries.len()));
    let previous = (index + entries.len() - 1) % entries.len();
    let next = (index + 1) % entries.len();
    Ok(ok(json!({
        "previous": roam_item(&entries[previous]),
        "current": roam_item(&entries[index]),
        "next": roam_item(&entries[next]),
        "total": entries.len(),
    })))
}

/// `GET /api/v1/track/roam-previous`：漫游上一首。
#[route(GET "/api/v1/track/roam-previous")]
async fn track_roam_previous(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let relative = query
        .get("relativeRoamId")
        .or_else(|| query.get("roamId"))
        .unwrap_or_default();
    let library = Library::load(&state);
    let entries = &library.entries;
    if let Some(response) = roam_error_if_empty(entries) {
        return Ok(response);
    }
    let index = entries
        .iter()
        .position(|entry| library::track_guid(&entry.path) == relative)
        .map(|index| (index + entries.len() - 1) % entries.len())
        .unwrap_or_else(|| random_roam_index(entries.len()));
    let previous = (index + entries.len() - 1) % entries.len();
    let next = (index + 1) % entries.len();
    Ok(ok(json!({
        "previous": roam_item(&entries[previous]),
        "current": roam_item(&entries[index]),
        "next": roam_item(&entries[next]),
        "total": entries.len(),
    })))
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
    let item_count = state.music_index.all_entries().len();
    Ok(ok(json!({
        "list": [{
            "guid": guid,
            "name": "Flux Music 音乐库",
            "path": root,
            "itemCount": item_count,
            "trackCount": item_count,
            "autoDownloadLyric": false,
            "metadataPreference": "local",
            "contentLastChangedAt": 0,
            "createdAt": 0,
            "updatedAt": 0,
            "accessStatus": 0,
        }],
        "total": 1,
    })))
}

fn folder_path(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_string()
}

fn is_under_folder(path: &str, parent: &str) -> bool {
    let path = folder_path(path);
    let parent = folder_path(parent);
    path == parent || path.starts_with(&format!("{parent}/"))
}

fn relative_to_folder(path: &str, parent: &str) -> Option<String> {
    let path = folder_path(path);
    let parent = folder_path(parent);
    path.strip_prefix(&format!("{parent}/")).map(str::to_string)
}

/// `GET /api/v1/folder-view/list`：按目录浏览音乐库。
///
/// 官方 App 的音乐库页优先使用这个接口；数据全部来自索引，不逐个 stat
/// 远程挂载，避免把移动端拖到超时。
#[route(GET "/api/v1/folder-view/list")]
async fn folder_view_list(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let query = QueryMap::from_cx(cx);
    let root = state
        .config
        .resolved_paths()
        .map(|paths| folder_path(&paths.download_root.to_string_lossy()))
        .unwrap_or_default();
    let requested = query
        .get("parentPath")
        .map(folder_path)
        .filter(|path| !path.is_empty());
    let parent = requested
        .filter(|path| is_under_folder(path, &root))
        .unwrap_or_else(|| root.clone());

    let library = Library::load(&state);
    let mut folders: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut tracks: Vec<&crate::storage::music_index_repo::MusicIndexEntry> = Vec::new();
    for entry in &library.entries {
        let Some(relative) = relative_to_folder(&entry.path, &parent) else {
            continue;
        };
        let mut components = relative.split('/');
        let Some(first) = components.next() else {
            continue;
        };
        if components.next().is_none() {
            tracks.push(entry);
        } else {
            *folders.entry(first.to_string()).or_default() += 1;
        }
    }

    tracks.sort_by_key(|left| left.title.to_lowercase());
    let track_values = tracks
        .iter()
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    let folder_values = folders
        .into_iter()
        .map(|(name, item_count)| {
            json!({
                "childrenLoaded": false,
                "isAdminDeleted": false,
                "itemCount": item_count,
                "name": name,
                "path": format!("{parent}/{name}"),
                "folders": [],
                "tracks": [],
            })
        })
        .collect::<Vec<Value>>();
    let name = std::path::Path::new(&parent)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "音乐库".to_string());
    let item_count = library
        .entries
        .iter()
        .filter(|entry| relative_to_folder(&entry.path, &parent).is_some())
        .count();
    let payload = json!({
        "folder": {
            "childrenLoaded": true,
            "isAdminDeleted": false,
            "itemCount": item_count,
            "name": name,
            "path": parent,
            "folders": folder_values,
            "tracks": track_values,
        },
        "sort": query.get("sort").unwrap_or("title,asc"),
    });
    Ok(ok(payload))
}

/// `POST /api/v1/folder-view/playable-tracks`：把选中的目录或曲目展开成可播放队列。
#[route(POST "/api/v1/folder-view/playable-tracks")]
async fn folder_view_playable_tracks(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let folder_paths = list_field(&payload, "folderPaths");
    let track_guids = list_field(&payload, "trackGUIDs");
    let library = Library::load(&state);
    let mut seen = std::collections::HashSet::new();
    let mut selected: Vec<&crate::storage::music_index_repo::MusicIndexEntry> = Vec::new();
    for guid in &track_guids {
        if let Some(entry) = library.find(guid) {
            if seen.insert(entry.path.clone()) {
                selected.push(entry);
            }
        }
    }
    for entry in &library.entries {
        if folder_paths
            .iter()
            .any(|folder| is_under_folder(&entry.path, folder))
            && seen.insert(entry.path.clone())
        {
            selected.push(entry);
        }
    }
    selected.sort_by_key(|left| left.title.to_lowercase());
    let tracks = selected
        .iter()
        .map(|entry| library::track_vo(entry, false))
        .collect::<Vec<Value>>();
    Ok(ok(json!({ "tracks": tracks })))
}

/// `POST /api/v1/folder-view/add-to-playlist`：把目录或曲目加入歌单。
#[route(POST "/api/v1/folder-view/add-to-playlist")]
async fn folder_view_add_to_playlist(cx: &Cx, body: Body) -> Result<Response> {
    let state = app(cx);
    if let Err(response) = require_session(cx, &state).await {
        return Ok(response);
    }
    let payload = read_json(body).await?;
    let playlist_guid = str_field(&payload, "playlistGUID");
    if playlist_guid.is_empty() {
        return Ok(bad_request("缺少 playlistGUID"));
    }
    let folder_paths = list_field(&payload, "folderPaths");
    let track_guids = list_field(&payload, "trackGUIDs");
    let library = Library::load(&state);
    let mut seen = std::collections::HashSet::new();
    let mut tracks = Vec::new();
    for guid in &track_guids {
        if let Some(entry) = library.find(guid) {
            if seen.insert(entry.path.clone()) {
                tracks.push((guid.clone(), entry.clone()));
            }
        }
    }
    for entry in &library.entries {
        if folder_paths
            .iter()
            .any(|folder| is_under_folder(&entry.path, folder))
            && seen.insert(entry.path.clone())
        {
            tracks.push((library::track_guid(&entry.path), entry.clone()));
        }
    }
    match playlists::add_tracks(&state, &playlist_guid, &tracks).await {
        Ok(playlist) => {
            let library = Library::load(&state);
            let value = playlists::local_vo(&library, &playlist)
                .unwrap_or_else(|| playlists::playlist_vo(&playlist));
            Ok(ok(value))
        }
        Err(error) => Ok(server_error(&error.to_string())),
    }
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
        // 入口探测
        .route(music_entry)
        .route(music_entry_slash)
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
        .route(search_track_post)
        .route(search_tracks_alias)
        .route(search_song_alias)
        .route(search_all_alias)
        .route(search_album)
        .route(search_artist)
        .route(search_playlist)
        .route(search_suggest)
        .route(search_index_rebuild)
        .route(search_index_status)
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
        .route(track_transcode_heartbeat)
        .route(track_transcode_heartbeat_get)
        .route(track_transcode_quit)
        .route(track_transcode_quit_get)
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
        .route(folder_view_list)
        .route(folder_view_playable_tracks)
        .route(folder_view_add_to_playlist)
        .route(authed_dir_list)
        .route(task_list)
        .route(task_cancel)
        .route(task_delete)
        .route(task_retry)
        // `/music/api/v1/**` 内部改写到 `/api/v1/**`
        .route(music_prefix)
        // `/flux-music/api/v1/**` 内部改写到 `/api/v1/**`（fnOS 反代入口）
        .route(flux_music_prefix)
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

/// `/flux-music/**` → `/api/**` 的内部改写。
///
/// fnOS 的 `/flux-music` 反向代理入口会保留路径前缀；去掉前缀后重新走一遍
/// 路由，手机端把服务器地址填成 `https://<FN ID>.5ddd.com/flux-music`
/// 也能连到同一套 `/api/v1/**` 兼容层。
#[route(* "/flux-music/{*rest}")]
pub async fn flux_music_prefix(cx: &Cx, body: Body) -> Result<Response> {
    let path = uri(cx).path().to_string();
    let query = uri(cx)
        .query()
        .map(|value| format!("?{value}"))
        .unwrap_or_default();
    let target = path.strip_prefix("/flux-music").unwrap_or(path.as_str());
    let target = if target.is_empty() { "/" } else { target };
    Err(rewrite(format!("{target}{query}"), body).into())
}

#[cfg(test)]
mod tests {
    use super::api_prefix;

    #[test]
    fn hls_prefix_matches_request_entry() {
        assert_eq!(
            api_prefix("/music/api/v1/track/hls/abc/song.m3u8"),
            "/music"
        );
        assert_eq!(
            api_prefix("/flux-music/api/v1/track/hls/abc/song.m3u8"),
            "/flux-music"
        );
        assert_eq!(api_prefix("/api/v1/track/hls/abc/song.m3u8"), "");
    }
}
