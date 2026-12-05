//! Scheduling page and actions.

use std::str::FromStr;

use serde::Deserialize;
use topcoat::{
    context::{context, Cx},
    router::{
        content::{Form, Html},
        error::{see_other, SeeOther},
        path_param, query_params, route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::{MusicPlatform, Quality, ScheduleTask, TaskKind},
    scheduler::cron_utils::{get_next_run, normalize, validate_cron},
    ui::{home::today_completed, render},
};

path_param!(schedule_id);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct ScheduleQuery {
    pub msg: Option<String>,
    pub err: Option<String>,
}

#[route(GET "/schedule")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<ScheduleQuery>(cx)?;
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let tasks = state.schedules.list().await.unwrap_or_default();
    let runs = state.schedules.list_runs(30).await.unwrap_or_default();
    let cfg = state.config.snapshot();

    let task_rows = if tasks.is_empty() {
        render::empty_state(
            "还没有定时任务",
            "使用下方表单创建每日推荐、榜单或歌单同步任务。",
        )
    } else {
        let mut html = String::from(
            r#"<table><thead><tr><th>任务</th><th>类型</th><th>计划</th><th>下次执行</th><th>上次执行</th><th>状态</th><th>操作</th></tr></thead><tbody>"#,
        );
        for task in &tasks {
            let next = task
                .next_run_at
                .map(|time| time.format("%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "—".to_string());
            let last = task
                .last_run_at
                .map(|time| time.format("%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "—".to_string());
            html.push_str(&format!(
                r#"<tr>
<td><strong>{name}</strong><div class="muted small mono">{cron}</div></td>
<td>{kind}<div class="muted small">{platform} · {quality}</div></td>
<td class="mono small">{cron}</td>
<td class="small">{next}</td>
<td class="small">{last}</td>
<td>{enabled}</td>
<td><div class="actions">
<form method="post" action="/schedule/{id}/toggle" class="inline-form"><button class="btn small">{toggle_label}</button></form>
<form method="post" action="/schedule/{id}/run" class="inline-form" onsubmit="return confirm('立即执行该任务？执行期间页面会等待完成。')"><button class="btn small">立即执行</button></form>
<form method="post" action="/schedule/{id}/delete" class="inline-form" onsubmit="return confirm('删除该定时任务？历史执行记录会一并删除。')"><button class="btn small danger">删除</button></form>
</div></td>
</tr>"#,
                name = render::esc(&task.name),
                cron = render::esc(&task.cron),
                kind = task.kind.label(),
                platform = task.platform.label(),
                quality = task.quality.short_label(),
                next = next,
                last = last,
                enabled = if task.enabled {
                    r#"<span class="badge ok">启用</span>"#
                } else {
                    r#"<span class="badge muted">停用</span>"#
                },
                toggle_label = if task.enabled { "停用" } else { "启用" },
                id = task.id,
            ));
        }
        html.push_str("</tbody></table>");
        format!(r#"<div class="table-scroll">{html}</div>"#)
    };

    let run_rows = if runs.is_empty() {
        r#"<p class="muted small">暂无执行记录。</p>"#.to_string()
    } else {
        let mut html = String::from(
            r#"<table><thead><tr><th>任务</th><th>开始</th><th>耗时</th><th>结果</th><th>下载 / 跳过 / 失败</th><th>消息</th></tr></thead><tbody>"#,
        );
        for run in &runs {
            html.push_str(&format!(
                r#"<tr><td>{name}</td><td class="small">{started}</td><td class="small">{duration}</td><td>{result}</td><td class="small">{downloaded} / {skipped} / {failed}</td><td class="small muted">{message}</td></tr>"#,
                name = render::esc(&run.task_name),
                started = run.started_at.format("%m-%d %H:%M:%S"),
                duration = run.duration_display(),
                result = if run.finished_at.is_none() {
                    r#"<span class="badge busy">执行中</span>"#.to_string()
                } else if run.success {
                    r#"<span class="badge ok">成功</span>"#.to_string()
                } else {
                    r#"<span class="badge bad">失败</span>"#.to_string()
                },
                downloaded = run.downloaded,
                skipped = run.skipped,
                failed = run.failed,
                message = render::esc(&run.message.chars().take(120).collect::<String>()),
            ));
        }
        html.push_str("</tbody></table>");
        format!(r#"<div class="table-scroll">{html}</div>"#)
    };

    let kind_options = TaskKind::all()
        .into_iter()
        .map(|kind| {
            format!(
                r#"<option value="{}">{}</option>"#,
                kind.key(),
                kind.label()
            )
        })
        .collect::<String>();
    let platform_options = format!(
        r#"{}<option value="both">两个平台各建一条（仅每日推荐）</option>"#,
        render::platform_options(MusicPlatform::Netease)
    );

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>自动化</span><h1>定时任务</h1><p>使用 Cron 计划自动下载每日推荐、官方榜单、歌单更新与音源仓库。</p></div>
</div>
{flash}
<div class="card section">
  <div class="section-title"><h2>任务列表</h2><span class="muted small">{count} 个任务</span></div>
  {task_rows}
</div>
<div class="card section">
  <h2>新建定时任务</h2>
    <p class="sub">Cron 支持 5 位（分 时 日 月 周）或 6 位（秒 分 时 日 月 周）。每日推荐可以为每个平台分别创建多条，互不覆盖。</p>
    <form method="post" action="/schedule/create">
      <div class="form-grid">
        <div class="full"><label class="field">任务名称</label><input type="text" name="name" required placeholder="例如：每日推荐"></div>
        <div><label class="field">任务类型</label><select name="kind">{kind_options}</select></div>
        <div><label class="field">平台</label><select name="platform">{platform_options}</select></div>
        <div><label class="field">音质</label><select name="quality">{quality_options}</select></div>
        <div><label class="field">Cron 表达式</label><input type="text" name="cron" value="{default_cron}" required hx-get="/api/cron/preview" hx-trigger="keyup changed delay:400ms, load" hx-target='#cron-preview' hx-include="closest form"><div id="cron-preview" class="small muted" style="margin-top:6px"></div></div>
        <div class="full"><label class="field">歌单链接（歌单同步时填写）</label><input type="text" name="playlist_input" placeholder="https://music.163.com/playlist?id=... 或 https://y.qq.com/n/ryqq/playlist/..."></div>
        <div><label class="field">榜单名称（官方榜单时填写）</label><input type="text" name="chart_name" placeholder="热歌榜 / 新歌榜 / 飙升榜 / 原创榜"></div>
        <div><label class="field">保存路径（可选）</label><input type="text" name="save_path" placeholder="{download_root}/每日推荐"></div>
      </div>
      <p class="muted small" style="margin-top:8px">平台选择「两个平台各建一条」时，会同时创建网易云与 QQ 音乐两条每日推荐任务，名称自动追加平台后缀。</p>
      <div class="actions" style="margin-top:16px"><button class="btn primary">创建任务</button></div>
    </form>
</div>
<div class="card section">
  <div class="section-title"><h2>最近执行记录</h2><span class="muted small">最多保留 100 条</span></div>
  {run_rows}
</div>"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        count = tasks.len(),
        kind_options = kind_options,
        platform_options = platform_options,
        quality_options = render::quality_options(cfg.download.default_quality),
        default_cron = TaskKind::DailyRecommend.default_cron(),
        download_root = render::esc(&state.download_root_display()),
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "定时任务",
        "/schedule",
        &body,
    )))
}

#[derive(Debug, Deserialize)]
pub struct ScheduleForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub quality: String,
    #[serde(default)]
    pub cron: String,
    #[serde(default)]
    pub playlist_input: String,
    #[serde(default)]
    pub chart_name: String,
    #[serde(default)]
    pub save_path: String,
}

fn redirect_error(error: impl std::fmt::Display) -> SeeOther {
    see_other(format!(
        "/schedule?err={}",
        crate::providers::encode_query(&error.to_string())
    ))
}

#[route(POST "/schedule/create")]
pub async fn create(cx: &Cx, Form(form): Form<ScheduleForm>) -> Result<SeeOther> {
    let state = app(cx);
    let kind = match TaskKind::from_key(form.kind.trim()) {
        Some(kind) => kind,
        None => return Ok(redirect_error("未知的任务类型")),
    };
    let both_platforms = form.platform.trim() == "both";
    if both_platforms && kind != TaskKind::DailyRecommend {
        return Ok(redirect_error("只有每日推荐支持同时创建两个平台"));
    }
    let platforms = if both_platforms {
        MusicPlatform::account_platforms().to_vec()
    } else {
        vec![MusicPlatform::from_str(form.platform.trim()).unwrap_or(MusicPlatform::Netease)]
    };
    let quality = Quality::from_str(form.quality.trim()).unwrap_or(Quality::Lossless);
    let name = form.name.trim();
    if name.is_empty() {
        return Ok(redirect_error("任务名称不能为空"));
    }
    let expression = normalize(&form.cron);
    if let Err(error) = validate_cron(&expression) {
        return Ok(redirect_error(error));
    }
    if kind.needs_playlist() && form.playlist_input.trim().is_empty() {
        return Ok(redirect_error("歌单同步任务必须填写歌单链接"));
    }

    let mut created = 0;
    for platform in platforms {
        let task_name = if both_platforms {
            format!("{} · {}", name, platform.label())
        } else {
            name.to_string()
        };
        let mut task = ScheduleTask::new(&task_name, kind);
        task.platform = platform;
        task.quality = quality;
        task.cron = form.cron.trim().to_string();
        task.save_path = Some(form.save_path.trim().to_string()).filter(|value| !value.is_empty());
        task.playlist_input =
            Some(form.playlist_input.trim().to_string()).filter(|value| !value.is_empty());
        task.chart_name =
            Some(form.chart_name.trim().to_string()).filter(|value| !value.is_empty());
        task.next_run_at = get_next_run(&expression).ok();

        if let Err(error) = state.schedules.insert(&task).await {
            return Ok(redirect_error(format!("保存任务失败：{error}")));
        }
        if task.enabled {
            if let Err(error) = state.cron.register(&task).await {
                tracing::warn!(%error, "注册定时任务失败");
                return Ok(redirect_error(format!(
                    "任务已保存，但注册调度失败：{error}"
                )));
            }
        }
        created += 1;
    }
    Ok(see_other(format!(
        "/schedule?msg={}",
        crate::providers::encode_query(&format!("已创建 {created} 个定时任务"))
    )))
}

#[route(POST "/schedule/{schedule_id}/toggle")]
pub async fn toggle(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = schedule_id(cx).to_string();
    let task = match state.schedules.get(&id).await {
        Ok(Some(task)) => task,
        Ok(None) => return Ok(see_other("/schedule?err=任务不存在")),
        Err(error) => return Ok(redirect_error(error)),
    };
    let enabled = !task.enabled;
    if let Err(error) = state.schedules.set_enabled(&id, enabled).await {
        return Ok(redirect_error(error));
    }
    if enabled {
        if let Ok(Some(task)) = state.schedules.get(&id).await {
            if let Err(error) = state.cron.register(&task).await {
                return Ok(redirect_error(format!("启用后注册失败：{error}")));
            }
        }
    } else {
        state.cron.unregister(&id).await;
    }
    Ok(see_other(format!(
        "/schedule?msg={}",
        if enabled {
            "任务已启用"
        } else {
            "任务已停用"
        }
    )))
}

#[route(POST "/schedule/{schedule_id}/delete")]
pub async fn delete(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = schedule_id(cx).to_string();
    state.cron.unregister(&id).await;
    match state.schedules.delete(&id).await {
        Ok(true) => Ok(see_other("/schedule?msg=任务已删除")),
        Ok(false) => Ok(see_other("/schedule?err=任务不存在")),
        Err(error) => Ok(redirect_error(error)),
    }
}

#[route(POST "/schedule/{schedule_id}/run")]
pub async fn run_now(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = schedule_id(cx).to_string();
    match state.cron.run_now(&id).await {
        Ok(report) => Ok(see_other(format!(
            "/schedule?msg={}",
            crate::providers::encode_query(&format!("执行完成：{}", report.message))
        ))),
        Err(error) => Ok(redirect_error(format!("执行失败：{error}"))),
    }
}
