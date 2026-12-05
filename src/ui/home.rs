//! Dashboard and quick download flow.

use chrono::Local;
use serde::Deserialize;
use topcoat::{
    context::{context, Cx},
    router::{
        content::{Form, Html},
        route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::{parse_playlist_refs, Quality, TaskStats},
    download_engine::task_scheduler::EnqueueOptions,
    storage::task_repo::TaskQuery,
    ui::render,
};

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

pub async fn today_completed(state: &AppState) -> u64 {
    let today = Local::now().date_naive();
    let tasks = state
        .tasks
        .list(&TaskQuery {
            status: Some("completed".to_string()),
            limit: 2000,
            ..Default::default()
        })
        .await
        .unwrap_or_default();
    tasks
        .iter()
        .filter(|task| {
            task.finished_at
                .map(|time| time.date_naive() == today)
                .unwrap_or(false)
        })
        .count() as u64
}

#[route(GET "/")]
pub async fn dashboard(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let batches = state.tasks.batches(6).await.unwrap_or_default();
    let accounts = state.accounts.list().await.unwrap_or_default();
    let usable_accounts = accounts.iter().filter(|account| account.usable()).count();
    let download_root = state.download_root_display();
    let cfg = state.config.snapshot();

    let batches_html = if batches.is_empty() {
        render::empty_state("还没有下载记录", "粘贴歌单链接，开始第一批量下载。")
    } else {
        let rows = batches
            .iter()
            .map(|batch| {
                format!(
                    r#"<tr>
<td><a href="/tasks?batch={batch_id}"><strong>{name}</strong></a><div class="muted small mono">{batch_id}</div></td>
<td>{total}</td>
<td><span class="badge ok">{completed}</span></td>
<td>{failed}</td>
<td class="muted small">{created}</td>
</tr>"#,
                    batch_id = render::attr(&batch.batch_id),
                    name = render::esc(&batch.playlist_name),
                    total = batch.total,
                    completed = batch.completed,
                    failed = batch.failed,
                    created = render::format_opt_time(batch.created_at),
                )
            })
            .collect::<String>();
        format!(
            r#"<table><thead><tr><th>歌单</th><th>总数</th><th>完成</th><th>失败</th><th>创建时间</th></tr></thead><tbody>{rows}</tbody></table>"#
        )
    };

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>音乐库工作台</span><h1>快速下载</h1><p>粘贴网易云 / QQ 音乐歌单链接，批量下载到本地音乐库。</p></div>
  <div class="actions"><a class="btn" href="/tasks">查看任务</a><a class="btn primary" href="/schedule">新建定时任务</a></div>
</div>

<div class="grid cols-4">
  <div class="card stat-card"><div class="stat-label"><span>任务总数</span><span>全部</span></div><div class="stat-value">{total}</div><div class="stat-foot">历史入队任务</div></div>
  <div class="card stat-card"><div class="stat-label"><span>已完成</span><span>{pct:.0}%</span></div><div class="stat-value">{completed}</div><div class="stat-foot">今日完成 {today} 首</div></div>
  <div class="card stat-card"><div class="stat-label"><span>进行中</span><span>实时</span></div><div class="stat-value">{active}</div><div class="stat-foot">并发上限 {concurrency}</div></div>
  <div class="card stat-card"><div class="stat-label"><span>失败</span><span>需处理</span></div><div class="stat-value">{failed}</div><div class="stat-foot">可在任务页重试</div></div>
</div>

<div class="card section quick-card">
  <span class="eyebrow"><span class="eyebrow-dot"></span>快速开始</span>
  <h2>把喜欢的歌单，收进自己的音乐库</h2>
  <p class="sub">支持每行一个链接，也可使用 <span class="mono">netease:歌单ID</span> 或 <span class="mono">qq:歌单ID</span>。下载目录默认为 <span class="mono">{download_root}</span>。</p>
  <form id="quick-form" onsubmit="return false">
    <div class="field-row">
      <label class="field" for="playlists">歌单链接</label>
      <textarea id="playlists" name="playlists" required placeholder="https://music.163.com/playlist?id=3778678&#10;https://y.qq.com/n/ryqq/playlist/7011264340"></textarea>
    </div>
    <div class="form-grid">
      <div><label class="field" for="quality">目标音质</label><select id="quality" name="quality">{quality_options}</select></div>
      <div><label class="field" for="custom_dir">本次保存子目录（可选）</label><input id="custom_dir" name="custom_dir" type="text" placeholder="例如：我的收藏 / 2026"></div>
    </div>
    <div class="actions" style="margin-top:16px">
      <button class="btn" hx-post="/api/playlists/preview" hx-target='#preview' hx-include='#quick-form' hx-indicator='#preview-loading'>解析预览</button>
      <button class="btn primary" hx-post="/api/downloads" hx-target='#result' hx-include='#quick-form' hx-indicator='#download-loading'>开始下载</button>
      <span id="preview-loading" class="htmx-indicator muted small">正在解析歌单…</span>
      <span id="download-loading" class="htmx-indicator muted small">正在创建任务…</span>
    </div>
  </form>
  <div id="preview" style="margin-top:18px"><div class="muted small">解析后会在这里显示歌单封面、曲目和预计可用音质。</div></div>
  <div id="result" style="margin-top:10px"></div>
</div>

<div class="grid cols-2 section">
  <div class="card">
    <div class="section-title"><h2>最近批次</h2><a class="small" href="/tasks">全部任务 →</a></div>
    {batches_html}
  </div>
  <div class="card">
    <h2>系统概览</h2>
    <p class="sub">当前运行配置与音源状态。</p>
    <dl class="kv">
      <dt>下载根目录</dt><dd class="mono">{download_root}</dd>
      <dt>默认音质</dt><dd>{default_quality}</dd>
      <dt>并发 / 重试</dt><dd>{concurrency} 并发 · {retries} 次重试</dd>
      <dt>LX 音源</dt><dd>{lx_count} 个可用</dd>
      <dt>登录账号</dt><dd>{usable_accounts} 个可用 · 共 {account_count} 个</dd>
      <dt>收藏歌单</dt><dd><a href="/playlists">前往歌单管理 →</a></dd>
      <dt>监听地址</dt><dd class="mono">{bind}</dd>
      <dt>运行时长</dt><dd>{uptime}</dd>
    </dl>
  </div>
</div>"#,
        total = stats.total,
        completed = stats.completed,
        today = today,
        active = stats.downloading + stats.pending + stats.paused,
        failed = stats.failed,
        pct = if stats.total == 0 {
            0.0
        } else {
            stats.completed as f64 / stats.total as f64 * 100.0
        },
        concurrency = cfg.download.max_concurrent,
        retries = cfg.download.max_retries,
        download_root = render::esc(&download_root),
        quality_options = render::quality_options(cfg.download.default_quality),
        default_quality = cfg.download.default_quality.label(),
        lx_count = state.providers.lx_sources().len(),
        usable_accounts = usable_accounts,
        account_count = accounts.len(),
        bind = render::esc(&cfg.basic.bind_address),
        uptime = render::esc(&state.uptime_display()),
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "快速下载",
        "/",
        &body,
    )))
}

#[derive(Debug, Deserialize)]
pub struct QuickForm {
    #[serde(default)]
    pub playlists: String,
    #[serde(default)]
    pub quality: String,
    #[serde(default)]
    pub custom_dir: String,
}

fn form_quality(form: &QuickForm, state: &AppState) -> Quality {
    form.quality
        .trim()
        .parse::<Quality>()
        .unwrap_or_else(|_| state.config.snapshot().download.default_quality)
}

fn playlist_card(playlist: &crate::core::Playlist) -> String {
    let cover = playlist
        .cover_url
        .as_deref()
        .map(|url| {
            format!(
                r#"<img src="{}" alt="" referrerpolicy="no-referrer" style="width:88px;height:88px;border-radius:12px;object-fit:cover;background:#eef2f8">"#,
                render::attr(url)
            )
        })
        .unwrap_or_else(|| r#"<div style="width:88px;height:88px;border-radius:12px;background:#eef2f8;display:grid;place-items:center;font-size:26px;color:#9db0c9">♪</div>"#.to_string());
    let total_secs: u32 = playlist
        .tracks
        .iter()
        .map(|track| track.duration_secs)
        .sum();
    let tracks = playlist
        .tracks
        .iter()
        .take(8)
        .enumerate()
        .map(|(position, track)| {
            format!(
                r#"<tr><td class="muted">{:02}</td><td><strong>{}</strong></td><td class="muted">{}</td><td class="muted">{}</td></tr>"#,
                position + 1,
                render::esc(&track.title),
                render::esc(&track.artist),
                render::esc(&track.album)
            )
        })
        .collect::<String>();
    let more = if playlist.tracks.len() > 8 {
        format!(
            r#"<div class="muted small" style="padding:8px 10px">仅展示前 8 首，共 {} 首</div>"#,
            playlist.tracks.len()
        )
    } else {
        String::new()
    };
    let duration = format!("{}:{:02}", total_secs / 60, total_secs % 60);
    format!(
        r#"<div class="card" style="box-shadow:none;margin-top:12px">
  <div style="display:flex;gap:14px;align-items:flex-start">
    {cover}
    <div style="flex:1;min-width:0">
      <div style="display:flex;justify-content:space-between;gap:10px;align-items:flex-start">
        <div><div style="font-size:16px;font-weight:650">{name}</div>
        <div class="muted small">{platform} · {creator} · {count} 首 · {duration}</div></div>
        <span class="badge ok">已解析</span>
      </div>
      <p class="muted small" style="margin:8px 0 0">{description}</p>
    </div>
  </div>
  <table style="margin-top:12px"><thead><tr><th>#</th><th>歌曲</th><th>艺术家</th><th>专辑</th></tr></thead><tbody>{tracks}</tbody></table>
  {more}
</div>"#,
        cover = cover,
        name = render::esc(&playlist.name),
        platform = playlist.platform.label(),
        creator = if playlist.creator.trim().is_empty() {
            "未知创建者".to_string()
        } else {
            render::esc(&playlist.creator)
        },
        count = playlist.tracks.len(),
        description = if playlist.description.trim().is_empty() {
            "暂无简介".to_string()
        } else {
            render::esc(&playlist.description.chars().take(180).collect::<String>())
        },
    )
}

#[route(POST "/api/playlists/preview")]
pub async fn preview(cx: &Cx, Form(form): Form<QuickForm>) -> Result<Html<String>> {
    let state = app(cx);
    let refs = parse_playlist_refs(&form.playlists)
        .into_iter()
        .collect::<crate::Result<Vec<_>>>();
    let refs = match refs {
        Ok(refs) => refs,
        Err(error) => {
            return Ok(Html(format!(
                r#"<div class="alert error">{}</div>"#,
                render::esc(&error.user_message())
            )))
        }
    };
    if refs.is_empty() {
        return Ok(Html(
            r#"<div class="alert error">没有识别到有效的歌单链接。</div>"#.to_string(),
        ));
    }

    let mut html = String::new();
    for reference in refs {
        match state
            .providers
            .playlist_detail(reference.platform, &reference.id)
            .await
        {
            Ok(playlist) => html.push_str(&playlist_card(&playlist)),
            Err(error) => {
                html.push_str(&format!(
                    r#"<div class="alert error">{}：{}</div>"#,
                    reference.platform.label(),
                    render::esc(&error.user_message())
                ));
                html.push_str(&format!(
                    r#"<p class="muted small">原始链接：<span class="mono">{}</span></p>"#,
                    render::esc(&reference.original)
                ));
            }
        }
    }
    Ok(Html(html))
}

#[route(POST "/api/downloads")]
pub async fn download(cx: &Cx, Form(form): Form<QuickForm>) -> Result<Html<String>> {
    let state = app(cx);
    let quality = form_quality(&form, &state);
    let custom_dir = form.custom_dir.trim().to_string();
    let refs = match parse_playlist_refs(&form.playlists)
        .into_iter()
        .collect::<crate::Result<Vec<_>>>()
    {
        Ok(refs) => refs,
        Err(error) => {
            return Ok(Html(format!(
                r#"<div class="alert error">{}</div>"#,
                render::esc(&error.user_message())
            )))
        }
    };
    if refs.is_empty() {
        return Ok(Html(
            r#"<div class="alert error">请至少提供一个歌单链接。</div>"#.to_string(),
        ));
    }

    let mut html = String::new();
    for reference in refs {
        match state
            .providers
            .playlist_detail(reference.platform, &reference.id)
            .await
        {
            Ok(playlist) => {
                let result = state
                    .engine
                    .enqueue(
                        &playlist.tracks,
                        EnqueueOptions {
                            playlist_name: playlist.name.clone(),
                            quality,
                            custom_dir: if custom_dir.is_empty() {
                                None
                            } else {
                                Some(custom_dir.clone())
                            },
                            start: true,
                        },
                    )
                    .await;
                match result {
                    Ok(tasks) => {
                        let batch = tasks
                            .first()
                            .map(|task| task.batch_id.clone())
                            .unwrap_or_default();
                        let queued = tasks
                            .iter()
                            .filter(|task| {
                                !matches!(task.status, crate::core::DownloadStatus::Skipped)
                            })
                            .count();
                        html.push_str(&format!(
                            r#"<div class="alert success">《{}》已创建任务：{} 首，跳过已存在 {} 首。<a href="/tasks?batch={}">查看进度 →</a></div>"#,
                            render::esc(&playlist.name),
                            queued,
                            tasks.len() - queued,
                            render::attr(&batch)
                        ));
                    }
                    Err(error) => html.push_str(&format!(
                        r#"<div class="alert error">《{}》创建任务失败：{}</div>"#,
                        render::esc(&playlist.name),
                        render::esc(&error.user_message())
                    )),
                }
            }
            Err(error) => html.push_str(&format!(
                r#"<div class="alert error">{}：{}</div>"#,
                reference.platform.label(),
                render::esc(&error.user_message())
            )),
        }
    }
    Ok(Html(html))
}

/// Shared stats helper for the dashboard tests.
pub fn empty_stats() -> TaskStats {
    TaskStats::default()
}
