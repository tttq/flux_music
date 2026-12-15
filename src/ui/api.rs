//! JSON endpoints and small HTMX fragments.

use serde_json::json;
use topcoat::{
    context::{context, Cx},
    router::{
        content::{Html, Json},
        query_params, route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::{MusicPlatform, Quality},
    scheduler::cron_utils::get_next_runs,
    storage::task_repo::TaskQuery,
    ui::render,
};

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[route(GET "/api/health")]
pub async fn health_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let db_ok = sqlx::query("SELECT 1")
        .fetch_one(&state.db.pool)
        .await
        .is_ok();
    Ok(Json(json!({
        "status": if db_ok { "ok" } else { "degraded" },
        "version": crate::app::APP_VERSION,
        "uptime": state.uptime_display(),
        "database": db_ok,
        "lx_sources": state.providers.lx_sources().len(),
        "playlists": state.playlists.counts().await.unwrap_or_default(),
        "time": chrono::Local::now().to_rfc3339(),
    })))
}

#[route(GET "/api/progress")]
pub async fn progress_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    Ok(Json(json!({
        "active": state.progress.active_count(),
        "jobs": state.progress.visible(),
    })))
}

#[route(GET "/api/stats")]
pub async fn stats_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let stats = state.engine.stats().await?;
    Ok(Json(json!(stats)))
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct ApiTasksQuery {
    pub status: Option<String>,
    pub batch: Option<String>,
    pub limit: Option<u32>,
}

#[route(GET "/api/tasks")]
pub async fn tasks_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let query = query_params::<ApiTasksQuery>(cx)?;
    let tasks = state
        .tasks
        .list(&TaskQuery {
            status: query.status.clone(),
            batch_id: query.batch.clone(),
            limit: query.limit.unwrap_or(200).clamp(1, 1000),
            offset: 0,
            ..Default::default()
        })
        .await?;
    Ok(Json(json!({ "count": tasks.len(), "tasks": tasks })))
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct CronPreviewQuery {
    pub expr: Option<String>,
    pub cron: Option<String>,
}

#[route(GET "/api/cron/preview")]
pub async fn cron_preview(cx: &Cx) -> Result<Html<String>> {
    let query = query_params::<CronPreviewQuery>(cx)?;
    let expr = query
        .expr
        .as_deref()
        .or(query.cron.as_deref())
        .unwrap_or("")
        .trim();
    if expr.is_empty() {
        return Ok(Html(
            r#"<span class="muted small">输入 Cron 表达式后显示未来 5 次执行时间。</span>"#
                .to_string(),
        ));
    }
    match get_next_runs(expr, 5) {
        Ok(runs) => {
            let items = runs
                .iter()
                .map(|run| {
                    format!(
                        r#"<li><span class="mono">{}</span></li>"#,
                        run.format("%Y-%m-%d %H:%M:%S")
                    )
                })
                .collect::<String>();
            Ok(Html(format!(
                r#"<div class="small"><span class="badge ok">表达式有效</span><ul style="margin:8px 0 0;padding-left:20px">{items}</ul></div>"#
            )))
        }
        Err(error) => Ok(Html(format!(
            r#"<div class="alert error" style="margin:0">{}</div>"#,
            render::esc(&error)
        ))),
    }
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub platform: Option<String>,
    pub limit: Option<u32>,
}

#[route(GET "/api/search")]
pub async fn search_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let query = query_params::<SearchQuery>(cx)?;
    let keyword = query.q.as_deref().unwrap_or("").trim();
    if keyword.is_empty() {
        return Ok(Json(json!({ "error": "缺少 q 参数", "tracks": [] })));
    }
    let platform = query
        .platform
        .as_deref()
        .and_then(|value| value.parse::<MusicPlatform>().ok())
        .unwrap_or(MusicPlatform::Netease);
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    match state.providers.search(platform, keyword, 1, limit).await {
        Ok(tracks) => Ok(Json(json!({ "count": tracks.len(), "tracks": tracks }))),
        Err(error) => Ok(Json(json!({
            "error": error.user_message(),
            "tracks": []
        }))),
    }
}

#[route(GET "/api/providers")]
pub async fn providers_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let lx = state
        .providers
        .lx_sources()
        .iter()
        .map(|source| {
            json!({
                "id": source.id,
                "name": source.name,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "official": ["netease", "qqmusic"],
        "lx": lx,
        "qualities": Quality::all().iter().map(|quality| json!({
            "key": quality.key(),
            "label": quality.label(),
        })).collect::<Vec<_>>(),
    })))
}

#[route(GET "/api/update")]
pub async fn update_api(cx: &Cx) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let status = state.updates.status();
    Ok(Json(json!({
        "current": status.current,
        "latest": status.latest,
        "stage": status.stage.key(),
        "available": status.stage == crate::update::UpdateStage::Available,
        "message": status.message,
        "notes": status.notes,
        "html_url": status.html_url,
        "checked_at": status.checked_at,
        "supported": status.supported,
        "auto_check": state.config.snapshot().update.auto_check,
        "auto_update": state.config.snapshot().update.auto_update,
    })))
}
