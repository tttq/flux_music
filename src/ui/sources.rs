//! LX source management: sync, test, toggle, rollback and custom import.

use serde::Deserialize;
use serde_json::json;
use topcoat::{
    context::{context, Cx},
    router::{
        content::{Form, Html, Json},
        error::{see_other, SeeOther},
        path_param, query_params, route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::{LxSource, SourceStatus, SourceTestMatrix, SourceTestTarget},
    lx_runtime::source_script::{prepare_script, suggested_id},
    ui::{home::today_completed, render},
};

path_param!(source_id);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct SourcesQuery {
    pub msg: Option<String>,
    pub err: Option<String>,
}

fn badge(status: SourceStatus) -> String {
    let class = match status {
        SourceStatus::Available => "ok",
        SourceStatus::Degraded => "warn",
        SourceStatus::Unavailable => "bad",
        SourceStatus::Disabled | SourceStatus::Unknown => "muted",
    };
    format!(r#"<span class="badge {}">{}</span>"#, class, status.label())
}

fn matrix_panel(matrix: Option<&SourceTestMatrix>, source_count: usize) -> String {
    let default_targets = [
        ("wy", "晴天"),
        ("tx", "发如雪"),
        ("kw", "起风了"),
        ("kg", "稻香"),
        ("mg", "起风了"),
    ];
    let choices = default_targets
        .iter()
        .map(|(platform, keyword)| {
            format!(
                r#"<label class="matrix-target-chip"><input type="checkbox" class="matrix-target" value="{platform}|{keyword}" checked> {label} · {keyword}</label>"#,
                platform = platform,
                keyword = keyword,
                label = match *platform {
                    "wy" => "网易云",
                    "tx" => "QQ 音乐",
                    "kw" => "酷我",
                    "kg" => "酷狗",
                    _ => "咪咕",
                }
            )
        })
        .collect::<String>();
    let result = match matrix {
        Some(matrix) => {
            let mut header = String::from("<th>音源</th><th>最高音质</th><th>结果</th>");
            for target in &matrix.targets {
                header.push_str(&format!("<th>{}</th>", render::esc(target)));
            }
            let mut rows = String::new();
            for row in &matrix.rows {
                let mut cells = String::new();
                for cell in &row.cells {
                    let (class, text) = match cell.status.as_str() {
                        "passed" => (
                            "ok",
                            cell.quality
                                .map(|quality| quality.short_label().to_string())
                                .unwrap_or_else(|| "通过".to_string()),
                        ),
                        "unsupported" => ("muted", "—".to_string()),
                        _ => ("bad", "×".to_string()),
                    };
                    cells.push_str(&format!(
                        r#"<td><span class="matrix-cell {class}" title="{}">{text}</span></td>"#,
                        render::attr(&cell.detail)
                    ));
                }
                rows.push_str(&format!(
                    r#"<tr>
<td><strong>{name}</strong><div class="muted small mono">{id}</div></td>
<td>{quality}</td>
<td>{status}</td>
{cells}
</tr>"#,
                    name = render::esc(&row.source_name),
                    id = render::attr(&row.source_id),
                    quality = row
                        .best_quality
                        .map(|quality| format!(r#"<span class="badge ok">{}</span>"#, quality.short_label()))
                        .unwrap_or_else(|| r#"<span class="badge bad">无</span>"#.to_string()),
                    status = if row.usable {
                        format!(r#"<span class="badge ok">可用</span><span class="muted small"> {:.0} 分</span>"#, row.score)
                    } else {
                        format!(r#"<span class="badge bad">不可用</span><span class="muted small"> {}</span>"#, row.error.as_deref().unwrap_or(""))
                    },
                    cells = cells,
                ));
            }
            format!(
                r#"<div class="matrix-summary">最近测试 {time} · 可用 <strong>{usable}</strong> / {total} 个音源 · 可用优先，按评分从高到低</div>
<div class="table-scroll matrix-table"><table><thead><tr>{header}</tr></thead><tbody>{rows}</tbody></table></div>"#,
                time = matrix.created_at.format("%m-%d %H:%M"),
                usable = matrix.usable,
                total = matrix.total,
                header = header,
                rows = rows,
            )
        }
        None => r#"<p class="muted small">还没有一键测试结果。选择目标歌曲后点击「开始一键测试」，任一音质可用即判定该音源可用。</p>"#.to_string(),
    };
    format!(
        r#"<div class="card section" id="source-matrix">
  <div class="section-title"><div><h2>一键测试全部音源</h2><p class="sub" style="margin:4px 0 0">初始化每个音源一次，依次测试多首目标歌曲；音质只要有一档通过，就判定该音源可用。</p></div></div>
  <form method="post" action="/sources/test-all" onsubmit="return buildMatrixTargets()">
    <div class="matrix-targets">{choices}</div>
    <div class="matrix-custom">
      <select id="matrix-custom-platform" aria-label="自定义测试平台"><option value="wy">网易云</option><option value="tx">QQ 音乐</option><option value="kw">酷我</option><option value="kg">酷狗</option><option value="mg">咪咕</option></select>
      <input type="text" id="matrix-custom-keyword" placeholder="追加自定义歌曲 / 歌手（可选）" aria-label="自定义测试歌曲">
    </div>
    <input type="hidden" name="targets" id="matrix-targets">
    <div class="actions" style="margin-top:14px"><button class="btn primary">开始一键测试</button><span class="muted small">{source_count} 个音源 × 多首目标歌曲，可能需要 3–6 分钟</span></div>
  </form>
  {result}
</div>"#,
        choices = choices,
        result = result,
        source_count = source_count,
    )
}

#[route(GET "/sources")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<SourcesQuery>(cx)?;
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let sources = state.sources_repo.list().await.unwrap_or_default();
    let cfg = state.config.snapshot();

    let sync_note = state
        .source_service
        .sync_note()
        .map(|message| {
            format!(
                r#"<div class="alert success">{}</div>"#,
                render::esc(&message)
            )
        })
        .unwrap_or_default();
    let matrix = state.source_matrix.read().clone();

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>音源仓库</span><h1>音源管理</h1><p>普通播放优先走 LX 高音质源；只有登录账号具备 VIP 时才优先官方源。修改后自动热更新。</p></div>
  <div class="actions">
    <form method="post" action="/sources/sync" class="inline-form" onsubmit="return confirm('从 pdone 仓库同步全部音源？将按设置的并发数并行下载并健康检查，可明显缩短耗时。')"><button class="btn primary">同步 pdone 仓库</button></form>
  </div>
</div>
{flash}
{sync_note}
{matrix_panel}
<div class="grid cols-3">
  <div class="card stat-card"><div class="stat-label">LX 音源</div><div class="stat-value">{lx_count}</div><div class="stat-foot">已导入脚本数量</div></div>
  <div class="card stat-card"><div class="stat-label">可用</div><div class="stat-value">{usable}</div><div class="stat-foot">通过健康测试</div></div>
  <div class="card stat-card"><div class="stat-label">官方音源</div><div class="stat-value">2</div><div class="stat-foot">网易云 · QQ 音乐</div></div>
</div>
<div class="card section">
  <details class="source-admin">
    <summary><strong>音源维护</strong> <span class="muted small">{lx_count} 个音源 · 展开后可启用/禁用</span></summary>
    {source_table}
  </details>
</div>
<div class="card section">
  <h2>导入自定义音源</h2>
  <p class="sub">选择 LX Music 音源 <span class="mono">.js</span> 文件，或直接粘贴脚本。选中文件后自动解析名称、版本、作者与音质；ID 留空会按文件名和脚本哈希自动生成。</p>
  <form method="post" action="/sources/import">
    <div class="form-grid">
      <div class="full">
        <label class="field">选择 JS 音源文件</label>
        <input type="file" id="source-file" accept=".js,text/javascript,application/javascript" onchange="loadSourceFile(this)">
        <p class="muted small" style="margin:6px 0 0">最大 2 MB。脚本只会在导入时进入沙箱执行健康测试。</p>
      </div>
      <div><label class="field">音源 ID（留空自动生成）</label><input type="text" id="source-id" name="id" placeholder="留空按文件名 + 哈希生成"></div>
      <div><label class="field">显示名称（可选）</label><input type="text" name="name" placeholder="默认读取脚本 @name"></div>
      <div class="full"><label class="field">脚本内容</label><textarea id="source-script" name="script" required style="min-height:220px;font-family:ui-monospace,Consolas,monospace;font-size:12px" placeholder="/* LX Music source script */" oninput="scheduleSourcePreview()"></textarea></div>
      <input type="hidden" name="file_name" id="source-file-name">
    </div>
    <div id="source-preview" class="source-preview"><span class="muted small">选择文件或粘贴脚本后，点击“解析信息”查看识别结果。</span></div>
    <div class="actions" style="margin-top:14px">
      <button class="btn" type="button" onclick="previewSourceScript()">解析信息</button>
      <button class="btn primary">导入并测试</button>
      <span class="muted small">导入后会立即执行一次完整健康测试</span>
    </div>
  </form>
</div>
<div class="card section">
  <h2>官方源说明</h2>
  <dl class="kv">
    <dt>请求间隔</dt><dd>{interval} 秒</dd>
    <dt>请求超时</dt><dd>{timeout} 秒</dd>
    <dt>健康测试</dt><dd>优先使用音源自带搜索；仅取链音源用平台目录样本测试任一已声明音质</dd>
    <dt>手动测试</dt><dd>先按平台搜索歌曲，选中后测试该歌曲的 320k / 无损取链；只生成报告，不改变音源状态，也不会自动回滚</dd>
    <dt>自动回滚</dt><dd>{rollback}</dd>
    <dt>自动更新</dt><dd>{auto_update} · {cron}</dd>
  </dl>
</div>"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        matrix_panel = matrix_panel(matrix.as_ref(), sources.len()),
        source_table = source_table(&sources),
        lx_count = sources.len(),
        usable = sources.iter().filter(|source| source.is_usable()).count(),
        interval = cfg.network.min_request_interval,
        timeout = cfg.network.request_timeout,
        rollback = if cfg.source_repo.auto_rollback {
            "开启"
        } else {
            "关闭"
        },
        auto_update = if cfg.source_repo.auto_update {
            "开启"
        } else {
            "关闭"
        },
        cron = render::esc(&cfg.source_repo.update_cron),
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "音源管理",
        "/sources",
        &body,
    )))
}

#[derive(Debug, Deserialize)]
pub struct TestAllForm {
    #[serde(default)]
    pub targets: String,
}

#[route(POST "/sources/test-all")]
pub async fn test_all(cx: &Cx, Form(form): Form<TestAllForm>) -> Result<SeeOther> {
    let state = app(cx);
    let mut targets = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in form.targets.lines() {
        for item in line.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let Some((platform, keyword)) = item.split_once('|') else {
                continue;
            };
            let platform = platform.trim().to_ascii_lowercase();
            let keyword = keyword.trim();
            if platform.is_empty() || keyword.is_empty() {
                continue;
            }
            if seen.insert(format!("{platform}|{keyword}")) {
                targets.push(SourceTestTarget {
                    platform,
                    keyword: keyword.to_string(),
                });
            }
        }
    }
    if targets.is_empty() {
        return Ok(see_other("/sources?err=请至少选择一个测试目标歌曲"));
    }
    if targets.len() > 8 {
        return Ok(see_other("/sources?err=一次最多测试 8 首目标歌曲"));
    }

    let job = state
        .progress
        .start("source_matrix", "一键测试全部音源", "准备测试目标");
    state.progress.set_reload(&job, true);
    let background = state.clone();
    let progress = state.progress.clone();
    let job_for_work = job.clone();
    tokio::spawn(async move {
        let hub = progress.clone();
        let job_cb = job_for_work.clone();
        let callback = std::sync::Arc::new(move |done: usize, total: usize, message: &str| {
            let percent = (done * 100).checked_div(total).unwrap_or(0) as u8;
            hub.update(&job_cb, percent, message);
        });
        let result = background
            .source_service
            .run_source_matrix(targets, callback)
            .await;
        match result {
            Ok(matrix) => {
                let summary = format!(
                    "一键测试完成：{} / {} 个音源可用",
                    matrix.usable, matrix.total
                );
                *background.source_matrix.write() = Some(matrix);
                background.refresh_lx_sources().await;
                progress.finish(&job, true, &summary);
            }
            Err(error) => {
                progress.finish(
                    &job,
                    false,
                    &format!("一键测试失败：{}", error.user_message()),
                );
            }
        }
    });
    Ok(see_other(
        "/sources?msg=一键测试已在后台开始，完成后自动刷新矩阵",
    ))
}

fn sorted_sources(sources: &[LxSource]) -> Vec<LxSource> {
    let mut sources = sources.to_vec();
    sources.sort_by(|left, right| {
        let left_usable = left.is_usable();
        let right_usable = right.is_usable();
        right_usable
            .cmp(&left_usable)
            .then_with(|| {
                if left_usable && right_usable {
                    right
                        .last_score
                        .unwrap_or(f64::NEG_INFINITY)
                        .total_cmp(&left.last_score.unwrap_or(f64::NEG_INFINITY))
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
    sources
}

fn source_table(sources: &[LxSource]) -> String {
    if sources.is_empty() {
        return render::empty_state(
            "还没有导入 LX 音源",
            "点击右上角“同步 pdone 仓库”，或在下方选择 JS 文件导入。",
        );
    }
    let rows = sorted_sources(sources)
        .iter()
        .map(|source| {
            let homepage = source
                .homepage
                .as_deref()
                .map(|url| {
                    format!(
                        r#"<a class="btn small" href="{}" target="_blank" rel="noreferrer">主页</a>"#,
                        render::attr(url)
                    )
                })
                .unwrap_or_default();
            let score = source
                .last_score
                .map(|score| format!(" · {score:.1} 分"))
                .unwrap_or_default();
            format!(
                r#"<tr>
<td><strong title="{description}">{name}</strong><div class="muted small mono">{id} · {kind}</div></td>
<td>{status}</td>
<td class="small">{qualities}</td>
<td class="mono small">{version}</td>
<td class="small muted">{last_test}{score}</td>
<td><div class="actions">{homepage}<form method="post" action="/sources/{id}/toggle" class="inline-form"><button class="btn small">{toggle}</button></form></div></td>
</tr>"#,
                description = render::attr(&source.description),
                name = render::esc(&source.name),
                id = render::attr(&source.id),
                kind = source.kind.label(),
                status = badge(source.status),
                qualities = render::esc(&source.qualities_label()),
                version = render::esc(&source.version),
                last_test = source
                    .last_tested_at
                    .map(|time| time.format("%m-%d %H:%M").to_string())
                    .unwrap_or_else(|| "未测试".to_string()),
                score = score,
                homepage = homepage,
                toggle = if source.is_enabled { "禁用" } else { "启用" },
            )
        })
        .collect::<String>();
    format!(
        r#"<p class="muted small" style="margin:12px 0 0">排序规则：可用音源优先，按最近测试评分从高到低；未测试、不可用与已禁用音源置底。</p>
<div class="table-scroll" style="margin-top:8px"><table><thead><tr><th>音源</th><th>状态</th><th>音质</th><th>版本</th><th>最近测试</th><th>操作</th></tr></thead><tbody>{rows}</tbody></table></div>"#
    )
}
fn redirect_error(error: impl std::fmt::Display) -> SeeOther {
    see_other(format!(
        "/sources?err={}",
        crate::providers::encode_query(&error.to_string())
    ))
}

#[route(POST "/sources/sync")]
pub async fn sync(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    if !state.source_service.try_begin_sync() {
        return Ok(see_other("/sources?msg=音源同步正在进行，请稍后刷新"));
    }
    let job = state
        .progress
        .start("source_sync", "同步 LX 音源仓库", "准备连接仓库");
    state.progress.set_reload(&job, true);
    let background = state.clone();
    let progress = state.progress.clone();
    let job_for_work = job.clone();
    tokio::spawn(async move {
        let hub = progress.clone();
        let result = background
            .source_service
            .sync_all_with(move |percent, detail| {
                hub.update(&job_for_work, percent, detail);
            })
            .await;
        let (ok, message) = match result {
            Ok(report) => (true, report.summary()),
            Err(error) => (false, format!("同步失败：{}", error.user_message())),
        };
        background.source_service.finish_sync(Some(message.clone()));
        progress.finish(&job, ok, &message);
        background.refresh_lx_sources().await;
    });
    Ok(see_other(
        "/sources?msg=同步已在后台并行开始，进度会显示在页面右上角",
    ))
}

#[derive(Debug, Deserialize)]
pub struct ManualTestForm {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub track: String,
}

#[derive(Debug, Deserialize)]
pub struct TestSearchForm {
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub keyword: String,
}

#[route(POST "/sources/{source_id}/test-search")]
pub async fn test_search(cx: &Cx, Form(form): Form<TestSearchForm>) -> Result<Html<String>> {
    let state = app(cx);
    let id = source_id(cx).to_string();
    let result = state
        .source_service
        .search_test_tracks(&id, &form.platform, &form.keyword)
        .await;
    match result {
        Ok(tracks) => Ok(Html(test_search_results_html(&id, &form.keyword, &tracks))),
        Err(error) => Ok(Html(format!(
            r#"<div class="alert error">{}</div>"#,
            render::esc(&error.user_message())
        ))),
    }
}

fn test_search_results_html(id: &str, keyword: &str, tracks: &[crate::core::Track]) -> String {
    if tracks.is_empty() {
        return format!(
            r#"<div class="alert error">没有找到「{}」，请换个关键词。</div>"#,
            render::esc(keyword)
        );
    }
    let rows = tracks
        .iter()
        .map(|track| {
            let json = serde_json::to_string(track).unwrap_or_default();
            let track_attr = render::attr(&json);
            format!(
                r#"<div class="test-track-row">
  <div class="test-track-meta"><strong>{title}</strong><span class="muted small">{artist} · {album} · {duration}</span></div>
  <div class="actions">
    <form hx-post="/sources/{id}/test-manual" hx-target='#manual-result-{id}' hx-swap="innerHTML" class="inline-form">
      <input type="hidden" name="mode" value="quick">
      <input type="hidden" name="track" value="{track}">
      <button class="btn small primary">测试 320k / 无损</button>
    </form>
    <form hx-post="/sources/{id}/test-manual" hx-target='#manual-result-{id}' hx-swap="innerHTML" class="inline-form">
      <input type="hidden" name="mode" value="full">
      <input type="hidden" name="track" value="{track}">
      <button class="btn small">完整测试</button>
    </form>
  </div>
</div>"#,
                title = render::esc(&track.title),
                artist = render::esc(&track.artist),
                album = render::esc(&track.album),
                duration = track.duration_display(),
                id = render::attr(id),
                track = track_attr,
            )
        })
        .collect::<String>();
    format!(
        r#"<div class="test-search-head small muted">找到 {} 首，选择一首开始测试</div>{rows}"#,
        tracks.len()
    )
}

#[route(POST "/sources/{source_id}/test-manual")]
pub async fn manual_test(cx: &Cx, Form(form): Form<ManualTestForm>) -> Result<Html<String>> {
    let state = app(cx);
    let id = source_id(cx).to_string();
    let mode = if form.mode.trim() == "full" {
        "full"
    } else {
        "quick"
    };
    let track: crate::core::Track = match serde_json::from_str(form.track.trim()) {
        Ok(track) => track,
        Err(_) => {
            return Ok(Html(
                r#"<div class="alert error">请先搜索并选择一首歌曲，再开始测试。</div>"#
                    .to_string(),
            ))
        }
    };
    let short = id.chars().take(8).collect::<String>();
    let job = state
        .progress
        .start("source_test", &format!("手动测试音源 {short}"), "准备测试");
    let hub = state.progress.clone();
    let job_for_work = job.clone();
    let result = state
        .source_service
        .manual_test_track(&id, mode, track, &move |percent, detail| {
            hub.update(&job_for_work, percent, detail)
        })
        .await;
    match result {
        Ok(report) => {
            let message = if report.passed {
                "测试通过"
            } else {
                "测试未通过"
            };
            state.progress.finish(
                &job,
                report.passed,
                &format!("{message} · 评分 {:.1}", report.score),
            );
            Ok(Html(manual_report_html(&report)))
        }
        Err(error) => {
            let message = format!("测试失败：{}", error.user_message());
            state.progress.finish(&job, false, &message);
            Ok(Html(format!(
                r#"<div class="alert error">{}</div>"#,
                render::esc(&message)
            )))
        }
    }
}

fn manual_report_html(report: &crate::core::ManualTestReport) -> String {
    let badge = if report.passed {
        r#"<span class="badge ok">通过</span>"#
    } else {
        r#"<span class="badge bad">未通过</span>"#
    };
    let mode = if report.mode == "full" {
        "完整检查"
    } else {
        "快速检查"
    };
    let rows = report
        .dimensions
        .iter()
        .map(|dimension| {
            let state = if dimension.passed {
                r#"<span class="badge ok">通过</span>"#
            } else {
                r#"<span class="badge bad">失败</span>"#
            };
            format!(
                r#"<tr><td><strong>{name}</strong></td><td>{state}</td><td>{score:.1}</td><td class="muted small">{detail}</td></tr>"#,
                name = render::esc(&dimension.name),
                state = state,
                score = dimension.score,
                detail = render::esc(&dimension.detail),
            )
        })
        .collect::<String>();
    let error = report
        .error
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(|value| {
            format!(
                r#"<p class="small" style="color:var(--bad)">{}</p>"#,
                render::esc(value)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<div class="manual-report">
  <div class="manual-report-head"><div><strong>手动测试报告</strong><span class="muted small">{mode} · {elapsed} ms · {time}</span></div>{badge}</div>
  {error}
  <div class="table-scroll"><table><thead><tr><th>检查项</th><th>结果</th><th>评分</th><th>详情</th></tr></thead><tbody>{rows}</tbody></table></div>
</div>"#,
        mode = mode,
        elapsed = report.elapsed_ms,
        time = report.tested_at.format("%m-%d %H:%M:%S"),
        badge = badge,
        error = error,
        rows = rows,
    )
}

fn refresh_in_background(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        state.refresh_lx_sources().await;
    });
}

#[route(POST "/sources/{source_id}/test")]
pub async fn test(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = source_id(cx).to_string();
    match state.source_service.test_source(&id).await {
        Ok(report) => Ok(see_other(format!(
            "/sources?msg={}",
            crate::providers::encode_query(&format!(
                "健康测试完成：{}，评分 {:.1}",
                if report.passed { "通过" } else { "未通过" },
                report.score
            ))
        ))),
        Err(error) => Ok(redirect_error(format!("测试失败：{error}"))),
    }
}

#[route(POST "/sources/{source_id}/toggle")]
pub async fn toggle(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = source_id(cx).to_string();
    let source = match state.sources_repo.get(&id).await {
        Ok(Some(source)) => source,
        Ok(None) => return Ok(see_other("/sources?err=音源不存在")),
        Err(error) => return Ok(redirect_error(error)),
    };
    if let Err(error) = state
        .sources_repo
        .set_enabled(&id, !source.is_enabled)
        .await
    {
        return Ok(redirect_error(error));
    }
    refresh_in_background(&state);
    Ok(see_other(format!(
        "/sources?msg=音源已{}",
        if source.is_enabled {
            "禁用"
        } else {
            "启用"
        }
    )))
}

#[derive(Debug, Deserialize)]
pub struct RollbackForm {
    #[serde(default)]
    pub version_id: String,
}

#[route(POST "/sources/{source_id}/rollback")]
pub async fn rollback(cx: &Cx, Form(form): Form<RollbackForm>) -> Result<SeeOther> {
    let state = app(cx);
    let id = source_id(cx).to_string();
    let version_id = form.version_id.trim().parse::<i64>().ok();
    match state.source_service.rollback(&id, version_id).await {
        Ok(source) => {
            refresh_in_background(&state);
            Ok(see_other(format!(
                "/sources?msg=已回滚到版本 {}",
                crate::providers::encode_query(&source.version)
            )))
        }
        Err(error) => Ok(redirect_error(format!("回滚失败：{error}"))),
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportForm {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub script: String,
    #[serde(default)]
    pub file_name: String,
}

#[derive(Debug, Deserialize)]
pub struct PreviewForm {
    #[serde(default)]
    pub script: String,
    #[serde(default)]
    pub file_name: String,
}

/// Parses a pasted or selected script without executing it.
///
/// Importing still performs the sandboxed init and health test; this endpoint
/// only returns JSDoc/static metadata so the form can show what was recognized.
#[route(POST "/sources/preview")]
pub async fn preview(cx: &Cx, Form(form): Form<PreviewForm>) -> Result<Json<serde_json::Value>> {
    let _ = cx;
    if form.script.trim().is_empty() {
        return Ok(Json(json!({"ok": false, "error": "音源脚本不能为空"})));
    }
    let id = suggested_id(&form.file_name, &form.script);
    match prepare_script(&id, &form.script) {
        Ok(prepared) => {
            let qualities = prepared
                .qualities
                .iter()
                .map(|quality| quality.short_label().to_string())
                .collect::<Vec<_>>();
            Ok(Json(json!({
                "ok": true,
                "id": prepared.id,
                "name": prepared.meta.name.unwrap_or_default(),
                "version": prepared.meta.version.unwrap_or_default(),
                "author": prepared.meta.author.unwrap_or_default(),
                "description": prepared.meta.description.unwrap_or_default(),
                "qualities": qualities,
                "bytes": form.script.len(),
                "lines": form.script.lines().count(),
            })))
        }
        Err(error) => Ok(Json(json!({
            "ok": false,
            "error": error.user_message(),
        }))),
    }
}

#[route(POST "/sources/import")]
pub async fn import(cx: &Cx, Form(form): Form<ImportForm>) -> Result<SeeOther> {
    let state = app(cx);
    let id = if form.id.trim().is_empty() {
        suggested_id(&form.file_name, &form.script)
    } else {
        form.id.trim().to_string()
    };
    let name = Some(form.name.trim()).filter(|value| !value.is_empty());
    match state
        .source_service
        .import_custom(&id, &form.script, name, true)
        .await
    {
        Ok(source) => {
            refresh_in_background(&state);
            Ok(see_other(format!(
                "/sources?msg={}",
                crate::providers::encode_query(&format!(
                    "音源 {}（{}）已导入，测试{}",
                    source.name,
                    source.id,
                    if source.is_usable() {
                        "通过"
                    } else {
                        "未通过"
                    }
                ))
            )))
        }
        Err(error) => Ok(redirect_error(format!("导入失败：{error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{SourceKind, SourceStatus};

    fn source(name: &str, status: SourceStatus, score: Option<f64>) -> LxSource {
        let now = chrono::Local::now();
        LxSource {
            id: name.to_string(),
            name: name.to_string(),
            version: "1.0.0".to_string(),
            author: String::new(),
            description: String::new(),
            homepage: None,
            kind: SourceKind::Repo,
            status,
            supported_qualities: Vec::new(),
            script_path: String::new(),
            script_hash: String::new(),
            is_enabled: status != SourceStatus::Disabled,
            last_tested_at: None,
            last_score: score,
            consecutive_failures: 0,
            priority: 0,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn usable_sources_come_first_and_higher_scores_win() {
        let sources = vec![
            source("不可用高音质", SourceStatus::Unavailable, Some(99.0)),
            source("可用低分", SourceStatus::Degraded, Some(61.0)),
            source("可用高分", SourceStatus::Available, Some(93.0)),
            source("禁用", SourceStatus::Disabled, Some(100.0)),
            source("未测试", SourceStatus::Unknown, None),
        ];
        let sorted = sorted_sources(&sources);
        let names = sorted
            .iter()
            .map(|source| source.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names[0], "可用高分");
        assert_eq!(names[1], "可用低分");
        assert!(sorted[2..].iter().all(|source| !source.is_usable()));
    }
}
