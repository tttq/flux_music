//! Download task list, batch actions and HTMX auto refresh.

use std::collections::BTreeSet;

use topcoat::{
    context::{context, Cx},
    router::{
        content::{Html, RawForm},
        error::{see_other, SeeOther},
        path_param, query_params, route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::{DownloadStatus, DownloadTask},
    download_engine::resolve_destination,
    storage::task_repo::TaskQuery,
    ui::{home::today_completed, render},
};

path_param!(task_id);
path_param!(batch_id);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct TasksQuery {
    pub status: Option<String>,
    pub batch: Option<String>,
    pub msg: Option<String>,
    pub err: Option<String>,
}

fn normalized_status(value: Option<&str>) -> String {
    match value.unwrap_or("all") {
        "active" | "completed" | "failed" | "skipped" | "cancelled" | "pending" | "downloading" => {
            value.unwrap_or("all").to_string()
        }
        _ => "all".to_string(),
    }
}

#[route(GET "/tasks")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<TasksQuery>(cx)?;
    let status = normalized_status(query.status.as_deref());
    let batch = query.batch.clone().unwrap_or_default();
    let msg = query.msg.clone();
    let err = query.err.clone();

    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let table = render_table(&state, &status, &batch).await;
    let batches = state.tasks.batches(50).await.unwrap_or_default();
    let batch_options = batches
        .iter()
        .map(|item| {
            format!(
                r#"<option value="{}"{}>{}（{}）</option>"#,
                render::attr(&item.batch_id),
                if item.batch_id == batch {
                    " selected"
                } else {
                    ""
                },
                render::esc(&item.playlist_name),
                item.batch_id
            )
        })
        .collect::<String>();
    let chips = [
        ("all", "全部", stats.total),
        ("active", "进行中", stats.downloading + stats.pending),
        ("completed", "已完成", stats.completed),
        ("failed", "失败", stats.failed),
        ("skipped", "已跳过", stats.skipped),
        ("cancelled", "已取消", stats.cancelled),
    ]
    .into_iter()
    .map(|(key, label, count)| {
        format!(
            r#"<a class="chip{}" href="/tasks?status={}#task-table">{} <span class="muted">{}</span></a>"#,
            if status == key { " active" } else { "" },
            key,
            label,
            count
        )
    })
    .collect::<String>();

    let refresh_href = format!(
        "/tasks?status={}&batch={}#task-table",
        crate::providers::encode_query(&status),
        crate::providers::encode_query(&batch)
    );

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>下载队列</span><h1>下载任务</h1><p>按歌单分组查看进度，支持取消、重试、继续与删除记录。已完成记录只清除列表，不删除文件；失败记录会连同失败信息和未完成缓存一起清除。</p></div>
  <div class="actions">
    <a class="btn" href="{refresh_href}" title="立即刷新任务列表和统计">刷新进度</a>
    <form method="post" action="/tasks/retry-failed" class="inline-form" data-task-action><button class="btn">重试失败任务</button></form>
    <form method="post" action="/tasks/resume" class="inline-form"><button class="btn">继续未完成任务</button></form>
    <form method="post" action="/tasks/delete-completed" class="inline-form" onsubmit="return confirm('删除所有已完成任务记录？只清除列表，不删除已下载的音频文件。')"><button class="btn danger">删除已完成</button></form>
    <form method="post" action="/tasks/delete-failed" class="inline-form" onsubmit="return confirm('删除所有失败任务记录？失败信息和未完成缓存会一并清除，音频文件不会删除。')"><button class="btn danger">删除失败</button></form>
  </div>
</div>
{flash}
<div class="grid cols-4">
  <div class="card stat-card"><div class="stat-label">全部任务</div><div class="stat-value">{total}</div></div>
  <div class="card stat-card"><div class="stat-label">进行中</div><div class="stat-value">{active}</div></div>
  <div class="card stat-card"><div class="stat-label">已完成</div><div class="stat-value">{completed}</div></div>
  <div class="card stat-card"><div class="stat-label">失败</div><div class="stat-value">{failed}</div></div>
</div>
<div class="card section">
  <div class="toolbar">
    <div class="filters">{chips}</div>
    <form method="get" action="/tasks" class="actions">
      <input type="hidden" name="status" value="{status}">
      <select name="batch" style="min-width:260px"><option value="">全部歌单批次</option>{batch_options}</select>
      <button class="btn small">筛选</button>
    </form>
  </div>
  <div class="task-bulk-bar">
    <form id="task-delete-form" method="post" action="/tasks/delete" class="inline-form" data-task-action></form>
    <label class="task-select-all-label"><input type="checkbox" id="task-select-all" onclick="toggleAllTaskSelection(this.checked)"> 全选当前列表</label>
    <span class="muted small" id="task-selected-count">已选 0 项</span>
    <button type="submit" form="task-delete-form" class="btn small danger" onclick="return confirm('删除选中的下载任务记录？已下载的音频文件会保留。')">删除选中</button>
  </div>
  {table}
</div>"#,
        flash = render::flash(msg.as_deref(), err.as_deref()),
        total = stats.total,
        active = stats.downloading + stats.pending,
        completed = stats.completed,
        failed = stats.failed,
        status = render::attr(&status),
        batch_options = batch_options,
        chips = chips,
        table = table,
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "下载任务",
        "/tasks",
        &body,
    )))
}

#[route(GET "/tasks/rows")]
pub async fn fragment(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<TasksQuery>(cx)?;
    let status = normalized_status(query.status.as_deref());
    let batch = query.batch.clone().unwrap_or_default();
    Ok(Html(render_table(&state, &status, &batch).await))
}

async fn render_table(state: &AppState, status: &str, batch: &str) -> String {
    let mut tasks = state
        .tasks
        .list(&TaskQuery {
            status: Some(status.to_string()),
            batch_id: if batch.is_empty() {
                None
            } else {
                Some(batch.to_string())
            },
            limit: 600,
            offset: 0,
        })
        .await
        .unwrap_or_default();
    // 旧版本留下的任务可能还没有 target_path。这里按当前命名模板补一个
    // 展示用预计路径，避免升级后历史任务一直显示“等待解析路径”。
    if let Ok(paths) = state.config.resolved_paths() {
        let config = state.config.snapshot();
        for task in &mut tasks {
            if task.target_path.is_none() {
                if let Ok(destination) = resolve_destination(
                    &config,
                    &paths,
                    &task.track,
                    &task.playlist_name,
                    task.quality,
                    task.quality.extension(),
                    task.custom_dir.as_deref(),
                ) {
                    task.target_path = Some(destination.relative);
                }
            }
        }
    }

    let refresh = format!(
        r#"data-task-refresh="/tasks/rows?status={}&batch={}""#,
        render::attr(status),
        render::attr(batch)
    );

    if tasks.is_empty() {
        return format!(
            r#"<div id="task-table" {}>{}</div>"#,
            refresh,
            render::empty_state(
                "没有符合条件的任务",
                "调整筛选条件，或在首页粘贴歌单链接开始下载。"
            )
        );
    }

    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<&DownloadTask>> =
        std::collections::HashMap::new();
    for task in &tasks {
        if !groups.contains_key(&task.batch_id) {
            order.push(task.batch_id.clone());
        }
        groups.entry(task.batch_id.clone()).or_default().push(task);
    }

    let mut html = format!(
        r#"<div id="task-table" {refresh}><div class="muted small" style="margin-bottom:10px">共 {count} 个任务</div>"#,
        count = tasks.len()
    );
    for batch_id in order {
        let group = &groups[&batch_id];
        let playlist_name = group
            .first()
            .map(|task| task.playlist_name.clone())
            .unwrap_or_default();
        let completed = group
            .iter()
            .filter(|task| matches!(task.status, DownloadStatus::Completed { .. }))
            .count();
        let failed = group
            .iter()
            .filter(|task| matches!(task.status, DownloadStatus::Failed { .. }))
            .count();
        let active = group
            .iter()
            .filter(|task| {
                !task.status.is_terminal() && !matches!(task.status, DownloadStatus::Paused)
            })
            .count();
        let paused = group
            .iter()
            .filter(|task| matches!(task.status, DownloadStatus::Paused))
            .count();
        let total = group.len();
        let finished = group
            .iter()
            .filter(|task| task.status.is_terminal())
            .count();
        let progress_sum: f32 = group
            .iter()
            .map(|task| match &task.status {
                DownloadStatus::Downloading { progress, .. } => progress.clamp(0.0, 100.0),
                status if status.is_terminal() => 100.0,
                _ => 0.0,
            })
            .sum();
        let batch_percent = if total == 0 {
            0.0
        } else {
            (progress_sum / total as f32).clamp(0.0, 100.0)
        };
        let rows = group.iter().map(|task| task_row(task)).collect::<String>();
        html.push_str(&format!(
            r#"<details class="batch" open>
  <summary>
    <span class="batch-name">{name}</span>
    <span class="pill mono">{batch_id}</span>
    <span class="muted small">{total} 首</span>
    <span class="muted small">{completed} 完成</span>
    {active_pill}{paused_pill}{failed_pill}
  </summary>
  <div class="batch-toolbar">
    <form method="post" action="/tasks/batch/{batch_id}/pause" class="inline-form" data-task-action><button class="btn small">暂停批次</button></form>
    <form method="post" action="/tasks/batch/{batch_id}/resume" class="inline-form" data-task-action><button class="btn small">继续批次</button></form>
    <form method="post" action="/tasks/batch/{batch_id}/cancel" class="inline-form" data-task-action><button class="btn small danger" onclick="return confirm('取消该批次所有未完成任务？')">取消未完成</button></form>
  </div>
  <div class="batch-progress" style="padding:0 14px 10px">
    <div class="progress-track" style="height:7px"><div class="progress-fill" style="width:{batch_percent:.1}%"></div></div>
    <div class="muted small" style="margin-top:5px">{finished}/{total} 已结束 · {batch_percent:.0}%</div>
  </div>
  <div class="table-scroll"><table><thead><tr><th class="check"><span class="sr-only">选择</span></th><th>歌曲</th><th>音源 / 音质</th><th style="width:210px">进度</th><th>状态</th><th>保存路径</th><th class="nowrap">操作</th></tr></thead><tbody>{rows}</tbody></table></div>
</details>"#,
            name = render::esc(&playlist_name),
            batch_id = render::attr(&batch_id),
            total = total,
            active_pill = if active > 0 {
                format!(r#"<span class="badge busy">{active} 进行中</span>"#)
            } else {
                String::new()
            },
            failed_pill = if failed > 0 {
                format!(r#"<span class="badge bad">{failed} 失败</span>"#)
            } else {
                String::new()
            },
            paused_pill = if paused > 0 {
                format!(r#"<span class="badge">{paused} 暂停</span>"#)
            } else {
                String::new()
            },
            completed = completed,
            finished = finished,
            batch_percent = batch_percent,
        ));
    }
    html.push_str("</div>");
    html
}

fn task_row(task: &DownloadTask) -> String {
    let source = task
        .source_used
        .as_deref()
        .unwrap_or_else(|| task.track.platform.label());
    let path = task
        .target_path
        .as_deref()
        .map(|path| {
            format!(
                r#"<span class="mono truncate" title="{}">{}</span>"#,
                render::attr(path),
                render::esc(path)
            )
        })
        .unwrap_or_else(|| r#"<span class="muted">等待解析路径</span>"#.to_string());
    let path_note = if task.target_path.is_some()
        && matches!(
            task.status,
            DownloadStatus::Pending | DownloadStatus::Resolving
        ) {
        r#"<div class="muted small" style="margin-top:3px">预计路径，解析完成后自动确认</div>"#
    } else {
        ""
    };
    let actions = if matches!(task.status, DownloadStatus::Paused) {
        format!(
            r#"<form method="post" action="/tasks/{id}/resume" class="inline-form" data-task-action><button class="btn small">继续</button></form><form method="post" action="/tasks/{id}/cancel" class="inline-form" data-task-action><button class="btn small danger">取消</button></form>"#,
            id = task.id
        )
    } else if matches!(
        task.status,
        DownloadStatus::Failed { .. } | DownloadStatus::Cancelled
    ) {
        format!(
            r#"<form method="post" action="/tasks/{id}/retry" class="inline-form" data-task-action><button class="btn small">重试</button></form><form method="post" action="/tasks/{id}/delete" class="inline-form" data-task-action onsubmit="return confirm('删除这条记录？失败信息会一并清除，已下载的音频文件不会删除。')"><button class="btn small danger">删除</button></form>"#,
            id = task.id
        )
    } else if task.status.is_terminal() {
        format!(
            r#"<form method="post" action="/tasks/{id}/delete" class="inline-form" data-task-action onsubmit="return confirm('删除这条记录？只清除列表，不删除已下载的音频文件。')"><button class="btn small danger">删除</button></form>"#,
            id = task.id
        )
    } else {
        format!(
            r#"<form method="post" action="/tasks/{id}/pause" class="inline-form" data-task-action><button class="btn small">暂停</button></form><form method="post" action="/tasks/{id}/cancel" class="inline-form" data-task-action><button class="btn small danger">取消</button></form>"#,
            id = task.id
        )
    };
    let error = task
        .error
        .as_deref()
        .map(|error| {
            format!(
                r#"<div class="small" style="color:#b33;max-width:280px" title="{}">{}</div>"#,
                render::attr(error),
                render::esc(&error.chars().take(70).collect::<String>())
            )
        })
        .unwrap_or_default();
    format!(
        r#"<tr>
<td class="check"><input type="checkbox" class="task-select" name="task_ids" value="{id}" form="task-delete-form" aria-label="选择任务" onchange="updateTaskSelection()"></td>
<td><strong>{title}</strong>{error}<div class="muted small">{artist} · {album}</div></td>
<td><span class="small">{source}</span><div class="muted small">{quality} · {platform}</div></td>
<td>{progress}</td>
<td>{status}</td>
<td>{path}{path_note}</td>
<td>{actions}</td>
</tr>"#,
        id = render::attr(&task.id.to_string()),
        title = render::esc(&task.track.title),
        artist = render::esc(&task.track.artist),
        album = render::esc(&task.track.album),
        source = render::esc(source),
        quality = task.quality.short_label(),
        platform = task.track.platform.label(),
        progress = render::progress_bar(&task.status),
        status = render::status_badge(&task.status),
        path = path,
        path_note = path_note,
        actions = actions,
    )
}

#[route(POST "/tasks/{task_id}/cancel")]
pub async fn cancel(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = task_id(cx).to_string();
    match state.engine.cancel(&id).await {
        Ok(true) => Ok(see_other("/tasks?msg=任务已取消")),
        Ok(false) => Ok(see_other("/tasks?err=任务不存在或已结束")),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/{task_id}/retry")]
pub async fn retry(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = task_id(cx).to_string();
    match state.engine.retry(&id).await {
        Ok(true) => Ok(see_other("/tasks?msg=已重新加入队列")),
        Ok(false) => Ok(see_other("/tasks?err=只有失败或取消的任务可以重试")),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/retry-failed")]
pub async fn retry_failed(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.engine.retry_failed().await {
        Ok(0) => Ok(see_other("/tasks?msg=没有可重试的失败任务")),
        Ok(count) => Ok(see_other(format!(
            "/tasks?msg={}",
            crate::providers::encode_query(&format!("已重新加入 {count} 个失败任务"))
        ))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/delete")]
pub async fn delete_selected(cx: &Cx, RawForm(body): RawForm) -> Result<SeeOther> {
    let state = app(cx);
    let ids = url::form_urlencoded::parse(&body)
        .filter(|(key, _)| key == "task_ids")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.trim().is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(see_other("/tasks?err=请先选择要删除的任务"));
    }
    match state.engine.delete_tasks(&ids).await {
        Ok(0) => Ok(see_other("/tasks?err=选中的任务已不存在")),
        Ok(count) => Ok(see_other(format!(
            "/tasks?msg={}",
            crate::providers::encode_query(&format!(
                "已删除 {count} 个任务记录，音频文件已保留；失败信息已一并清除"
            ))
        ))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/{task_id}/delete")]
pub async fn delete_one(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = task_id(cx).to_string();
    match state.engine.delete_tasks(&[id]).await {
        Ok(0) => Ok(see_other("/tasks?err=任务不存在")),
        Ok(_) => Ok(see_other(format!(
            "/tasks?msg={}",
            crate::providers::encode_query("已删除任务记录，已下载的音频文件已保留")
        ))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/delete-completed")]
pub async fn delete_completed(cx: &Cx) -> Result<SeeOther> {
    delete_terminal(cx, "completed", "已完成任务记录", "音频文件已保留").await
}

#[route(POST "/tasks/delete-failed")]
pub async fn delete_failed(cx: &Cx) -> Result<SeeOther> {
    delete_terminal(cx, "failed", "失败任务记录", "失败信息已一并清除").await
}

async fn delete_terminal(cx: &Cx, status: &str, label: &str, suffix: &str) -> Result<SeeOther> {
    let state = app(cx);
    match state.engine.delete_terminal(status).await {
        Ok(0) => Ok(see_other(format!(
            "/tasks?msg={}",
            crate::providers::encode_query(&format!("没有可删除的{label}"))
        ))),
        Ok(count) => Ok(see_other(format!(
            "/tasks?msg={}",
            crate::providers::encode_query(&format!("已删除 {count} 条{label}，{suffix}"))
        ))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/{task_id}/pause")]
pub async fn pause(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = task_id(cx).to_string();
    match state.engine.pause(&id).await {
        Ok(true) => Ok(see_other("/tasks?msg=任务已暂停")),
        Ok(false) => Ok(see_other("/tasks?err=任务不存在或已结束")),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/{task_id}/resume")]
pub async fn resume_task(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = task_id(cx).to_string();
    match state.engine.resume(&id).await {
        Ok(true) => Ok(see_other("/tasks?msg=任务已继续")),
        Ok(false) => Ok(see_other("/tasks?err=只有暂停的任务可以继续")),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/batch/{batch_id}/pause")]
pub async fn pause_batch(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = batch_id(cx).to_string();
    match state.engine.pause_batch(&id).await {
        Ok(count) => Ok(see_other(format!("/tasks?msg=已暂停 {count} 个任务"))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/batch/{batch_id}/resume")]
pub async fn resume_batch(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = batch_id(cx).to_string();
    match state.engine.resume_batch(&id).await {
        Ok(count) => Ok(see_other(format!("/tasks?msg=已继续 {count} 个任务"))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/batch/{batch_id}/cancel")]
pub async fn cancel_batch(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = batch_id(cx).to_string();
    match state.engine.cancel_batch(&id).await {
        Ok(count) => Ok(see_other(format!("/tasks?msg=已取消 {count} 个任务"))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/resume")]
pub async fn resume(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.engine.resume_pending().await {
        Ok(count) => Ok(see_other(format!("/tasks?msg=已恢复 {count} 个任务"))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/tasks/clear-finished")]
pub async fn clear(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.engine.clear_finished().await {
        Ok(count) => Ok(see_other(format!("/tasks?msg=已清除 {count} 条任务记录"))),
        Err(error) => Ok(see_other(format!(
            "/tasks?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

pub fn status_keys() -> Vec<&'static str> {
    BTreeSet::from(["all", "active", "completed", "failed"])
        .into_iter()
        .collect()
}
