//! Playlist library: account playlists, shared imports and detail pages.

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
    core::{
        is_qq_toplist, qq_chart_order, ChartMeta, MusicAccount, MusicPlatform, PlaylistOrigin,
        Quality, SavedPlaylist,
    },
    download_engine::task_scheduler::EnqueueOptions,
    ui::{home::today_completed, render},
};

path_param!(playlist_id);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct PlaylistsQuery {
    pub tab: Option<String>,
    pub platform: Option<String>,
    pub msg: Option<String>,
    pub err: Option<String>,
}

fn format_duration(seconds: u32) -> String {
    if seconds == 0 {
        "—".to_string()
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

fn cover(playlist: &SavedPlaylist, class: &str) -> String {
    match &playlist.cover_url {
        Some(url) if !url.trim().is_empty() => format!(
            r#"<img class="{class}" src="{}" alt="" referrerpolicy="no-referrer" loading="lazy">"#,
            render::attr(url)
        ),
        _ => format!(
            r#"<span class="{class} playlist-cover-fallback"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/></svg></span>"#,
            class = class
        ),
    }
}

fn playlist_card(playlist: &SavedPlaylist, actions: &str) -> String {
    let creator = if playlist.creator.trim().is_empty() {
        "未知创建者".to_string()
    } else {
        render::esc(&playlist.creator)
    };
    let collected = if playlist.subscribed {
        r#"<span class="badge warn">收藏</span>"#
    } else {
        r#"<span class="badge muted">创建</span>"#
    };
    let origin = if playlist.origin == PlaylistOrigin::Account {
        collected
    } else if playlist.platform == MusicPlatform::QQMusic && is_qq_toplist(&playlist.remote_id) {
        r#"<span class="badge ok">官方榜单</span>"#
    } else {
        r#"<span class="badge ok">本地</span>"#
    };
    let count = playlist.track_count.max(playlist.tracks.len() as u32);
    let count_label = if count == 0 {
        "待同步".to_string()
    } else {
        format!("{count} 首")
    };
    format!(
        r#"<div class="playlist-card-wrap"><a class="playlist-card" href="/playlists/{id}">
  <div class="playlist-cover-wrap">{cover}</div>
  <div class="playlist-card-body">
    <div class="playlist-card-top"><span class="badge">{platform}</span>{origin}</div>
    <h3>{name}</h3>
    <p>{creator} · {count_label}</p>
    {synced}
  </div>
</a>{actions}</div>"#,
        id = render::attr(&playlist.id),
        cover = cover(playlist, "playlist-cover"),
        platform = playlist.platform.label(),
        name = render::esc(&playlist.name),
        creator = creator,
        count_label = count_label,
        origin = origin,
        synced = playlist
            .last_synced_at
            .map(|time| format!(
                r#"<span class="playlist-sync">同步于 {}</span>"#,
                time.format("%m-%d %H:%M")
            ))
            .unwrap_or_default(),
        actions = actions,
    )
}

fn account_card_actions(playlist: &SavedPlaylist) -> String {
    format!(
        r#"<div class="playlist-card-actions">
  <form method="post" action="/playlists/{id}/import-local" class="inline-form"><button class="btn small">导入到本地</button></form>
  <form method="post" action="/playlists/{id}/cache" class="inline-form"><button class="btn small">下载到缓存</button></form>
</div>"#,
        id = render::attr(&playlist.id)
    )
}

fn grid(playlists: &[SavedPlaylist], with_actions: bool) -> String {
    if playlists.is_empty() {
        return render::empty_state("暂无歌单", "点击上方按钮刷新或导入分享歌单。");
    }
    format!(
        r#"<div class="playlist-grid">{}</div>"#,
        playlists
            .iter()
            .map(|playlist| {
                let actions = if with_actions {
                    account_card_actions(playlist)
                } else {
                    String::new()
                };
                playlist_card(playlist, &actions)
            })
            .collect::<String>()
    )
}

fn sort_local(playlists: &mut [SavedPlaylist]) {
    playlists.sort_by_key(|playlist| {
        (
            qq_chart_order(playlist.platform, &playlist.remote_id).unwrap_or(usize::MAX),
            std::cmp::Reverse(playlist.updated_at),
        )
    });
}

/// Lists every official QQ chart with its current issue and whether it is
/// already subscribed. Adding one is enough: the sync worker then keeps it
/// fresh and downloads the whole chart.
fn chart_panel(catalog: &[ChartMeta], added: &std::collections::HashSet<String>) -> String {
    if catalog.is_empty() {
        return r#"<div class="playlist-empty-inline">尚未获取 QQ 音乐官方榜单目录，服务启动后约 20 秒会自动拉取，稍后回到本页即可。</div>"#.to_string();
    }
    let mut rows = String::new();
    for meta in catalog {
        let period = meta.period_label();
        let update = meta.update_time.clone();
        let action = if added.contains(&meta.id) {
            r#"<span class="badge ok">已添加</span>"#.to_string()
        } else {
            format!(
                r#"<form method="post" action="/playlists/charts/add" class="inline-form"><input type="hidden" name="remote_id" value="{id}"><button class="btn small">添加</button></form>"#,
                id = render::attr(&meta.id)
            )
        };
        rows.push_str(&format!(
            r#"<tr><td><strong>{title}</strong></td><td class="muted small">{group}</td><td class="small mono">{period}</td><td class="muted small">{update} · {freq}</td><td class="small">{total} 首</td><td>{action}</td></tr>"#,
            title = render::esc(&meta.title),
            group = render::esc(&meta.group),
            period = render::esc(&period),
            update = render::esc(&update),
            freq = render::esc(&meta.frequency_label()),
            total = meta.total,
            action = action,
        ));
    }
    format!(
        r#"<div class="table-scroll"><table><thead><tr><th>榜单</th><th>分组</th><th>当前期</th><th>更新</th><th>规模</th><th>操作</th></tr></thead><tbody>{rows}</tbody></table></div>"#
    )
}

fn account_section(
    platform: MusicPlatform,
    account: Option<&MusicAccount>,
    playlists: &[SavedPlaylist],
) -> String {
    let status = match account {
        Some(account) => format!(
            r#"<span class="account-chip">{avatar}<span>{name}</span>{vip}</span>"#,
            avatar = account
                .avatar_url
                .as_deref()
                .filter(|url| !url.trim().is_empty())
                .map(|url| format!(
                    r#"<img src="{}" alt="" referrerpolicy="no-referrer">"#,
                    render::attr(url)
                ))
                .unwrap_or_else(|| r#"<span class="account-dot">♪</span>"#.to_string()),
            name = render::esc(&account.account_name),
            vip = if account.vip_level == crate::core::VipLevel::None {
                String::new()
            } else {
                format!(
                    r#"<span class="badge ok">{}</span>"#,
                    render::esc(&account.display_vip())
                )
            }
        ),
        None => r#"<span class="badge muted">未登录</span>"#.to_string(),
    };
    let action = if account.is_some() {
        format!(
            r#"<div class="playlist-section-actions">
  <form method="post" action="/playlists/refresh" class="inline-form"><input type="hidden" name="platform" value="{platform}"><button class="btn small">刷新该平台</button></form>
  <form method="post" action="/playlists/import-local-all" class="inline-form" onsubmit="return confirm('把当前所有账号歌单复制为本地歌单？已存在的会更新。')"><input type="hidden" name="platform" value="{platform}"><button class="btn small">一键导入全部</button></form>
  <form method="post" action="/playlists/cache-all" class="inline-form" onsubmit="return confirm('把当前平台所有账号歌单加入缓存下载队列？')"><input type="hidden" name="platform" value="{platform}"><button class="btn small">一键缓存全部</button></form>
</div>"#,
            platform = platform.key()
        )
    } else {
        r#"<a class="btn small" href="/accounts">去添加账号</a>"#.to_string()
    };
    let empty = if account.is_none() {
        r#"<div class="playlist-empty-inline">登录该平台账号后，可在这里读取「我创建的歌单」与「我收藏的歌单」。</div>"#.to_string()
    } else if playlists.is_empty() {
        r#"<div class="playlist-empty-inline">还没有同步歌单，点击「刷新该平台」从账号读取。</div>"#
            .to_string()
    } else {
        grid(playlists, true)
    };
    format!(
        r#"<section class="playlist-section">
  <div class="section-title"><div class="playlist-section-title"><h2>{label}</h2>{status}</div>{action}</div>
  {empty}
</section>"#,
        label = platform.label(),
        status = status,
        action = action,
        empty = empty,
    )
}

#[route(GET "/playlists")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<PlaylistsQuery>(cx)?;
    let tab = match query.tab.as_deref() {
        Some("account") => "account",
        _ => "local",
    };
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let (account_count, local_count) = state.playlists.counts().await.unwrap_or_default();

    let mut sections = String::new();
    for platform in MusicPlatform::account_platforms() {
        let account = state.accounts.selected(platform).await.ok().flatten();
        let all = state
            .playlists
            .list(PlaylistOrigin::Account, Some(platform), 500)
            .await
            .unwrap_or_default();
        let playlists = match &account {
            Some(account) => all
                .into_iter()
                .filter(|playlist| playlist.account_id == account.id.to_string())
                .collect::<Vec<_>>(),
            None => Vec::new(),
        };
        sections.push_str(&account_section(platform, account.as_ref(), &playlists));
    }

    let mut local_playlists = state
        .playlists
        .list(PlaylistOrigin::Imported, None, 500)
        .await
        .unwrap_or_default();
    sort_local(&mut local_playlists);
    let chart_added: std::collections::HashSet<String> = local_playlists
        .iter()
        .filter(|playlist| {
            playlist.platform == MusicPlatform::QQMusic && is_qq_toplist(&playlist.remote_id)
        })
        .map(|playlist| playlist.remote_id.clone())
        .collect();
    let chart_catalog = state.chart_sync.cached_catalog();
    let chart_html = chart_panel(&chart_catalog, &chart_added);
    let chart_added_count = chart_added.len();
    let chart_total = chart_catalog.len();

    let tab_link = |key: &str, label: &str, count: u64| {
        format!(
            r#"<a class="tab{}" href="/playlists?tab={}">{}<span>{}</span></a>"#,
            if tab == key { " active" } else { "" },
            key,
            label,
            count
        )
    };

    let account_panel = format!(
        r#"<div class="card section">
  <div class="section-title">
    <div><h2>账号歌单</h2><p class="sub" style="margin:4px 0 0">从当前登录账号读取，收藏与创建分开标记；切换账号后刷新即可。</p></div>
    <form method="post" action="/playlists/refresh" class="inline-form"><button class="btn primary">刷新全部账号歌单</button></form>
  </div>
  {sections}
</div>"#
    );

    let local_panel = format!(
        r#"<div class="card section">
  <div class="section-title"><div><h2>本地歌单</h2><p class="sub" style="margin:4px 0 0">默认榜单与手动导入的歌单都在这里，优先展示且不依赖账号登录。</p></div><span class="muted small">{local_count} 个</span></div>
  {local}
</div>
<div class="card section">
  <div class="section-title"><div><h2>QQ 音乐官方榜单</h2><p class="sub" style="margin:4px 0 0">官方换榜（日榜每日、周榜每周）后自动重新抓取并下载整张榜单；失败的歌曲会按 5 分钟到 6 小时退避重试，直到全部下载完成。</p></div><span class="muted small">已添加 {chart_added_count} / {chart_total}</span></div>
  {chart_html}
</div>
<div class="grid cols-3 section">
  <div class="card">
    <h2>导入分享歌单</h2>
    <p class="sub">粘贴别人分享的网易云 / QQ 音乐歌单链接，每行一个；导入后会保存歌曲快照到本地。</p>
    <form method="post" action="/playlists/import">
      <label class="field">歌单链接或 ID</label>
      <textarea name="input" rows="6" required placeholder="https://music.163.com/playlist?id=...&#10;https://y.qq.com/n/ryqq/playlist/..."></textarea>
      <div class="actions" style="margin-top:14px"><button class="btn primary">导入并保存</button></div>
    </form>
  </div>
  <div class="card">
    <h2>导入网易云 CSV</h2>
    <p class="sub">选择网易云导出的 CSV，或直接粘贴内容。需要包含歌名、歌手与歌曲ID列；详情接口不可用时仍会保留 CSV 基础信息导入。</p>
    <form method="post" action="/playlists/import-csv">
      <label class="field">CSV 文件</label>
      <input type="file" accept=".csv,text/csv" onchange="loadCsvFile(this,'csv-text','csv-name')">
      <label class="field" style="margin-top:10px">CSV 内容</label>
      <textarea id="csv-text" name="csv" rows="4" required placeholder="歌曲名称,歌手,歌曲ID"></textarea>
      <label class="field" style="margin-top:10px">歌单名称（默认 CSV 文件名）</label>
      <input type="text" id="csv-name" name="name" placeholder="默认使用 CSV 文件名">
      <input type="hidden" id="csv-filename" name="filename">
      <div class="actions" style="margin-top:14px"><button class="btn primary">导入 CSV</button></div>
    </form>
  </div>
</div>"#,
        local_count = local_count,
        local = grid(&local_playlists, false),
        chart_added_count = chart_added_count,
        chart_total = chart_total,
        chart_html = chart_html,
    );

    let panel = if tab == "local" {
        local_panel
    } else {
        account_panel
    };
    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>媒体库</span><h1>歌单管理</h1></div>
  <div class="page-actions">
    <a class="btn" href="/">粘贴链接快速下载</a>
  </div>
</div>
{flash}
<div class="tabs">{local_tab}{account_tab}</div>
{panel}"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        local_tab = tab_link("local", "本地歌单", local_count),
        account_tab = tab_link("account", "账号歌单", account_count),
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "歌单管理",
        "/playlists",
        &body,
    )))
}

#[derive(Debug, Deserialize)]
pub struct RefreshForm {
    #[serde(default)]
    pub platform: String,
}

#[route(POST "/playlists/refresh")]
pub async fn refresh(cx: &Cx, Form(form): Form<RefreshForm>) -> Result<SeeOther> {
    let state = app(cx);
    let platform = if form.platform.trim().is_empty() {
        None
    } else {
        match MusicPlatform::from_str(form.platform.trim()) {
            Ok(platform) => Some(platform),
            Err(error) => {
                return Ok(see_other(format!(
                    "/playlists?err={}",
                    crate::providers::encode_query(&error.user_message())
                )))
            }
        }
    };
    let title = match platform {
        Some(platform) => format!("同步 {} 歌单", platform.label()),
        None => "同步全部账号歌单".to_string(),
    };
    let job = state.progress.start("playlist_sync", &title, "准备同步");
    state.progress.set_reload(&job, true);
    let background = state.clone();
    let progress = state.progress.clone();
    let job_for_work = job.clone();
    tokio::spawn(async move {
        let reports = match platform {
            Some(platform) => {
                let hub = progress.clone();
                let job = job_for_work.clone();
                vec![(
                    platform,
                    background
                        .playlists
                        .refresh_platform_with(platform, move |percent, message| {
                            hub.update(&job, percent, message);
                        })
                        .await,
                )]
            }
            None => {
                let hub = progress.clone();
                let job = job_for_work.clone();
                background
                    .playlists
                    .refresh_all_with(move |percent, message| {
                        hub.update(&job, percent, message);
                    })
                    .await
            }
        };
        let mut messages = Vec::new();
        let mut errors = Vec::new();
        for (platform, result) in reports {
            match result {
                Ok(report) => messages.push(format!(
                    "{}：{} 个（收藏 {}）· {}",
                    platform.label(),
                    report.total,
                    report.collected,
                    report.account_name
                )),
                Err(error) => {
                    errors.push(format!("{}：{}", platform.label(), error.user_message()))
                }
            }
        }
        let success = !messages.is_empty() && errors.is_empty();
        let mut message = if messages.is_empty() {
            "没有可刷新的账号".to_string()
        } else {
            format!("已同步 {}", messages.join("；"))
        };
        if !errors.is_empty() {
            message.push_str("；未完成：");
            message.push_str(&errors.join("；"));
        }
        state.playlist_files.notify_change();
        state
            .progress
            .finish(&job, success && errors.is_empty(), &message);
    });
    Ok(see_other(
        "/playlists?tab=account&msg=同步已在后台开始，进度会显示在页面右上角",
    ))
}

#[derive(Debug, Deserialize)]
pub struct ImportForm {
    #[serde(default)]
    pub input: String,
}

#[route(POST "/playlists/import")]
pub async fn import(cx: &Cx, Form(form): Form<ImportForm>) -> Result<SeeOther> {
    let state = app(cx);
    let report = state.playlists.import_shared(&form.input).await;
    if report.imported.is_empty() && !report.errors.is_empty() {
        return Ok(see_other(format!(
            "/playlists?tab=local&err={}",
            crate::providers::encode_query(&report.errors.join("；"))
        )));
    }
    state.playlist_files.notify_change();
    let names = report
        .imported
        .iter()
        .map(|playlist| format!("《{}》{} 首", playlist.name, playlist.track_count))
        .collect::<Vec<_>>()
        .join("、");
    let mut message = format!("已导入 {}", names);
    if !report.errors.is_empty() {
        message.push_str("；部分失败：");
        message.push_str(&report.errors.join("；"));
    }
    if report.imported.len() == 1 {
        return Ok(see_other(format!(
            "/playlists/{}?msg={}",
            report.imported[0].id,
            crate::providers::encode_query(&message)
        )));
    }
    Ok(see_other(format!(
        "/playlists?tab=local&msg={}",
        crate::providers::encode_query(&message)
    )))
}

#[derive(Debug, Deserialize)]
pub struct CsvImportForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub csv: String,
}

/// Uses the selected CSV file name as the playlist name, falling back to the
/// manual name field when the browser does not provide a file name.
fn csv_playlist_name(name: &str, filename: &str) -> String {
    let name = name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    let base = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(filename)
        .trim();
    let stem = if base.to_ascii_lowercase().ends_with(".csv") {
        base[..base.len() - 4].trim()
    } else {
        base
    };
    stem.to_string()
}

#[route(POST "/playlists/import-csv")]
pub async fn import_csv(cx: &Cx, Form(form): Form<CsvImportForm>) -> Result<SeeOther> {
    let state = app(cx);
    let name = csv_playlist_name(&form.name, &form.filename);
    match state.playlists.import_csv(&name, &form.csv).await {
        Ok(report) => {
            state.playlist_files.notify_change();
            let mut message = format!(
                "已导入《{}》{} 首",
                report.playlist.name, report.playlist.track_count
            );
            if report.fallback > 0 {
                message.push_str(&format!("，其中 {} 首暂用 CSV 基础信息", report.fallback));
            }
            Ok(see_other(format!(
                "/playlists/{}?msg={}",
                report.playlist.id,
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/playlists?tab=local&err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct ChartAddForm {
    #[serde(default)]
    pub remote_id: String,
}

/// Adds one official QQ chart and kicks the sync worker immediately so the
/// whole chart is enqueued without waiting for the next poll.
#[route(POST "/playlists/charts/add")]
pub async fn add_chart(cx: &Cx, Form(form): Form<ChartAddForm>) -> Result<SeeOther> {
    let state = app(cx);
    let remote_id = form.remote_id.trim();
    let Some(meta) = state
        .chart_sync
        .cached_catalog()
        .into_iter()
        .find(|meta| meta.id == remote_id)
    else {
        return Ok(see_other(format!(
            "/playlists?tab=local&err={}",
            crate::providers::encode_query("榜单目录尚未加载，请稍后再试")
        )));
    };
    let name = format!("QQ 音乐{}", meta.title);
    match state.playlists.ensure_chart(&meta.id, &name).await {
        Ok(playlist) => {
            state.playlist_files.notify_change();
            let sync = state.chart_sync.clone();
            tokio::spawn(async move {
                if let Err(error) = sync.tick().await {
                    tracing::warn!(%error, "添加榜单后立即同步失败");
                }
            });
            Ok(see_other(format!(
                "/playlists?tab=local&msg={}",
                crate::providers::encode_query(&format!(
                    "已添加《{}》，正在同步并自动下载整张榜单",
                    playlist.name
                ))
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/playlists?tab=local&err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct DetailQuery {
    pub msg: Option<String>,
    pub err: Option<String>,
    pub fn_msg: Option<String>,
    pub fn_err: Option<String>,
}

#[route(GET "/playlists/{playlist_id}")]
pub async fn detail(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    let query = query_params::<DetailQuery>(cx)?;
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;

    let playlist = match state.playlists.detail(&id).await {
        Ok(playlist) => playlist,
        Err(error) => {
            let body = format!(
                r#"<div class="page-head"><div><span class="eyebrow"><span class="eyebrow-dot"></span>歌单</span><h1>无法打开歌单</h1></div></div>
<div class="alert error">{}</div>
<p><a class="btn" href="/playlists">返回歌单管理</a></p>"#,
                render::esc(&error.user_message())
            );
            return Ok(Html(render::shell(
                &state,
                &stats,
                today,
                "歌单详情",
                "/playlists",
                &body,
            )));
        }
    };

    let local_paths = playlist
        .tracks
        .iter()
        .filter_map(|track| {
            state
                .engine
                .local_path(track)
                .map(|path| (track.match_key(), path))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let local_count = local_paths.len();
    let track_count = playlist.track_count.max(playlist.tracks.len() as u32);
    let tracks = if playlist.tracks.is_empty() {
        r#"<p class="muted small">该歌单还没有歌曲快照。默认榜单会在打开时自动同步；账号歌单请先在歌单管理页刷新账号歌单后重试。</p>"#.to_string()
    } else {
        let default_quality = state.config.snapshot().download.default_quality;
        let mut html = format!(
            r#"<div class="track-toolbar">
  <span class="muted small">已选 <strong id="selected-track-count">0</strong> 首</span>
  <form id="download-selected-form" method="post" action="/playlists/{id}/download-selected" class="inline-form">
    <input type="hidden" name="indices" id="selected-indices">
    <select name="quality" style="max-width:150px">{quality_options}</select>
    <button class="btn primary" type="button" onclick="downloadSelectedTracks()">下载选中</button>
  </form>
  <span class="muted small">默认音质 {default_quality}；全部音源都没有时才自动降一级</span>
</div>
<div class="table-scroll"><table id="playlist-tracks" data-playlist-id="{id}"><thead><tr><th class="check"><input type="checkbox" id="track-select-all" onchange="toggleTrackSelection(this.checked)" aria-label="全选歌曲"></th><th>#</th><th>歌曲</th><th>艺术家</th><th>专辑</th><th>时长</th><th>音质</th><th>下载</th></tr></thead><tbody>"#,
            id = render::attr(&playlist.id),
            quality_options = render::quality_options(default_quality),
            default_quality = default_quality.label(),
        );
        for (index, track) in playlist.tracks.iter().enumerate() {
            let local = local_paths
                .get(&track.match_key())
                .map(|path| {
                    format!(
                        r#" <span class="badge ok" title="{}">本地</span>"#,
                        render::attr(&path.to_string_lossy())
                    )
                })
                .unwrap_or_default();
            html.push_str(&format!(
                r#"<tr data-title="{title}" data-artist="{artist}" data-cover="{cover}" data-duration="{duration}">
<td class="check"><input class="track-check" type="checkbox" value="{index}" onchange="updateSelectedCount()" aria-label="选择 {title}"></td>
<td class="track-index"><button class="track-play" type="button" data-index="{index}" aria-label="播放 {title}">▶</button><span class="mono">{number:02}</span></td>
<td><strong>{title}</strong>{vip}{local}</td>
<td class="muted">{artist}</td>
<td class="muted">{album}</td>
<td class="muted small">{length}</td>
<td class="small">{qualities}</td>
<td><button class="icon-btn track-download" type="button" data-index="{index}" onclick="downloadSingleTrack({index})" title="下载这首" aria-label="下载 {title}">↓</button></td>
</tr>"#,
                title = render::attr(&track.title),
                artist = render::attr(&track.artist),
                cover = render::attr(track.cover_url.as_deref().unwrap_or("")),
                duration = track.duration_secs,
                index = index,
                number = index + 1,
                vip = if track.vip {
                    r#" <span class="badge warn">VIP</span>"#
                } else {
                    ""
                },
                local = local,
                album = render::esc(&track.album),
                length = format_duration(track.duration_secs),
                qualities = track
                    .qualities
                    .iter()
                    .map(|quality| quality.short_label())
                    .collect::<Vec<_>>()
                    .join(" / "),
            ));
        }
        html.push_str("</tbody></table></div>");
        html
    };
    let play_all = if playlist.tracks.is_empty() {
        String::new()
    } else {
        format!(
            r#"<button class="btn" type="button" data-play-all="{}">▶ 播放全部</button>"#,
            render::attr(&playlist.id)
        )
    };

    let manage_html = if playlist.origin == PlaylistOrigin::Imported {
        format!(
            r#"<form method="post" action="/playlists/{}/delete" class="inline-form" onsubmit="return confirm('删除这个本地歌单及其歌曲快照？已下载文件不会删除。')"><button class="btn danger">删除本地歌单</button></form>"#,
            playlist.id
        )
    } else {
        format!(
            r#"<form method="post" action="/playlists/{}/import-local" class="inline-form"><button class="btn">导入到本地歌单</button></form>"#,
            render::attr(&playlist.id)
        )
    };
    let origin_badge = if playlist.origin == PlaylistOrigin::Account {
        r#"<span class="badge ok">账号歌单</span>"#.to_string()
    } else {
        r#"<span class="badge">本地歌单</span>"#.to_string()
    };
    let total_seconds: u32 = playlist
        .tracks
        .iter()
        .map(|track| track.duration_secs)
        .sum();
    let fn_music_configured = state.config.snapshot().fn_music.is_configured();
    let fn_music_button = if fn_music_configured {
        format!(
            r#"<form method="post" action="/playlists/{}/sync-fnmusic" class="inline-form" onsubmit="return confirm('把该歌单中已匹配的本地歌曲同步到飞牛音乐？')"><button class="btn">同步到飞牛音乐</button></form>"#,
            render::attr(&playlist.id)
        )
    } else {
        r#"<a class="btn" href="/settings#fn-music">配置飞牛同步</a>"#.to_string()
    };

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span><a href="/playlists">歌单管理</a> / 详情</span><h1>歌单详情</h1></div>
  <div class="page-actions"><a class="btn" href="/playlists">← 返回歌单</a></div>
</div>
{flash}
{fn_notice}
<div class="playlist-hero">
  {cover}
  <div class="playlist-hero-copy">
    <div class="playlist-card-top"><span class="badge">{platform}</span>{origin}{subscribed}</div>
    <h2>{name}</h2>
    <p class="playlist-hero-meta">{creator} · {count} · {duration} · 本地 {local_count} 首</p>
    <p class="muted small">{description}</p>
    <div class="actions">
      {play_all}
      <form method="post" action="/playlists/{id}/download" class="inline-form">
        <select name="quality" style="max-width:150px">{quality_options}</select>
        <button class="btn primary">下载全部到音乐库</button>
      </form>
      <form method="post" action="/playlists/{id}/cache" class="inline-form">
        <button class="btn">下载全部到缓存</button>
      </form>
      <a class="btn" href="/playlists/{id}/export-m3u8" title="立即刷新本地已有歌曲的歌单文件，供飞牛音乐/Navidrome/Jellyfin 读取">刷新歌单文件</a>
      {fn_music_button}
      {manage_html}
    </div>
  </div>
</div>
<div class="card section">
  <div class="section-title"><h2>歌曲列表</h2><span class="muted small">共 {count}</span></div>
  {tracks}
</div>"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        fn_notice = render::side_notice(query.fn_msg.as_deref(), query.fn_err.as_deref()),
        cover = cover(&playlist, "playlist-hero-cover"),
        platform = playlist.platform.label(),
        origin = origin_badge,
        subscribed = if playlist.subscribed {
            r#"<span class="badge warn">收藏</span>"#
        } else {
            ""
        },
        name = render::esc(&playlist.name),
        creator = if playlist.creator.trim().is_empty() {
            "未知创建者".to_string()
        } else {
            render::esc(&playlist.creator)
        },
        count = if track_count == 0 {
            "待同步".to_string()
        } else {
            format!("{track_count} 首")
        },
        local_count = local_count,
        duration = if total_seconds == 0 {
            "时长未知".to_string()
        } else {
            format!(
                "{} 小时 {} 分",
                total_seconds / 3600,
                (total_seconds % 3600) / 60
            )
        },
        description = if playlist.description.trim().is_empty() {
            "暂无简介".to_string()
        } else {
            render::esc(&playlist.description.chars().take(260).collect::<String>())
        },
        quality_options = render::quality_options(state.config.snapshot().download.default_quality),
        play_all = play_all,
        id = playlist.id,
        manage_html = manage_html,
        fn_music_button = fn_music_button,
        tracks = tracks,
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "歌单详情",
        "/playlists",
        &body,
    )))
}

#[route(GET "/playlists/{playlist_id}/export-m3u8")]
pub async fn export_m3u8(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    let playlist = match state.playlists.detail(&id).await {
        Ok(playlist) => playlist,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists?err={}",
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    match state.playlist_files.sync_playlist(&playlist).await {
        Ok(report) => Ok(see_other(format!(
            "/playlists/{}?msg={}",
            playlist.id,
            crate::providers::encode_query(&format!(
                "已生成 {} 首本地歌曲到 {}，{} 首尚未下载",
                report.exported,
                report.path.display(),
                report.missing
            ))
        ))),
        Err(error) => Ok(see_other(format!(
            "/playlists/{}?err={}",
            playlist.id,
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/playlists/{playlist_id}/sync-fnmusic")]
pub async fn sync_fnmusic(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    let playlist = match state.playlists.detail(&id).await {
        Ok(playlist) => playlist,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists?err={}",
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    match state.fn_music.sync_playlist(&playlist).await {
        Ok(report) => Ok(see_other(format!(
            "/playlists/{}?fn_msg={}",
            playlist.id,
            crate::providers::encode_query(&report.summary())
        ))),
        Err(error) => Ok(see_other(format!(
            "/playlists/{}?fn_err={}",
            playlist.id,
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct DownloadForm {
    #[serde(default)]
    pub quality: String,
}

#[route(POST "/playlists/{playlist_id}/download")]
pub async fn download(cx: &Cx, Form(form): Form<DownloadForm>) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    let playlist = match state.playlists.detail(&id).await {
        Ok(playlist) => playlist,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists/{}?err={}",
                id,
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    if playlist.tracks.is_empty() {
        return Ok(see_other(format!(
            "/playlists/{}?err={}",
            id,
            crate::providers::encode_query("歌单没有可下载的歌曲")
        )));
    }
    let quality = Quality::from_str(form.quality.trim())
        .unwrap_or(state.config.snapshot().download.default_quality);
    match state
        .engine
        .enqueue(
            &playlist.tracks,
            EnqueueOptions {
                playlist_name: playlist.name.clone(),
                quality,
                custom_dir: None,
                start: true,
            },
        )
        .await
    {
        Ok(tasks) => {
            let skipped = tasks
                .iter()
                .filter(|task| matches!(task.status, crate::core::DownloadStatus::Skipped))
                .count();
            Ok(see_other(format!(
                "/playlists/{}?msg={}",
                id,
                crate::providers::encode_query(&format!(
                    "已加入下载队列：{} 首，跳过 {} 首",
                    tasks.len() - skipped,
                    skipped
                ))
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/playlists/{}?err={}",
            id,
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct SelectedDownloadForm {
    #[serde(default)]
    pub indices: String,
    #[serde(default)]
    pub quality: String,
}

fn parse_indices(input: &str, len: usize) -> Vec<usize> {
    let mut indices = input
        .split(',')
        .filter_map(|value| value.trim().parse::<usize>().ok())
        .filter(|index| *index < len)
        .collect::<Vec<_>>();
    indices.sort_unstable();
    indices.dedup();
    indices
}

async fn enqueue_tracks(
    state: &AppState,
    playlist: &SavedPlaylist,
    tracks: &[crate::core::Track],
    quality: Quality,
    cache_only: bool,
) -> crate::error::Result<Vec<crate::core::DownloadTask>> {
    // Library downloads go straight to the album/artist tree. Only cache
    // downloads keep a playlist-named folder, because that directory is a
    // disposable cache rather than the media library.
    let custom_dir = if cache_only {
        let folder = state
            .config
            .resolved_paths()
            .map(|paths| paths.data_dir.join("缓存").join("歌单"))
            .unwrap_or_else(|_| std::path::PathBuf::from("缓存/歌单"));
        Some(
            folder
                .join(crate::config::paths::sanitize_component(&playlist.name))
                .to_string_lossy()
                .to_string(),
        )
    } else {
        None
    };
    state
        .engine
        .enqueue(
            tracks,
            EnqueueOptions {
                playlist_name: playlist.name.clone(),
                quality,
                custom_dir,
                start: true,
            },
        )
        .await
}

#[route(POST "/playlists/{playlist_id}/download-selected")]
pub async fn download_selected(
    cx: &Cx,
    Form(form): Form<SelectedDownloadForm>,
) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    let playlist = match state.playlists.detail(&id).await {
        Ok(playlist) => playlist,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists/{}?err={}",
                id,
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    let indices = parse_indices(&form.indices, playlist.tracks.len());
    if indices.is_empty() {
        return Ok(see_other(format!(
            "/playlists/{}?err={}",
            id,
            crate::providers::encode_query("请先选择要下载的歌曲")
        )));
    }
    let tracks = indices
        .iter()
        .filter_map(|index| playlist.tracks.get(*index).cloned())
        .collect::<Vec<_>>();
    let quality = Quality::from_str(form.quality.trim())
        .unwrap_or(state.config.snapshot().download.default_quality);
    match enqueue_tracks(&state, &playlist, &tracks, quality, false).await {
        Ok(tasks) => {
            let skipped = tasks
                .iter()
                .filter(|task| matches!(task.status, crate::core::DownloadStatus::Skipped))
                .count();
            Ok(see_other(format!(
                "/playlists/{}?msg={}",
                id,
                crate::providers::encode_query(&format!(
                    "已加入下载队列：{} 首，跳过 {} 首",
                    tasks.len().saturating_sub(skipped),
                    skipped
                ))
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/playlists/{}?err={}",
            id,
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/playlists/{playlist_id}/cache")]
pub async fn cache(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    let playlist = match state.playlists.detail(&id).await {
        Ok(playlist) => playlist,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists/{}?err={}",
                id,
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    if playlist.tracks.is_empty() {
        return Ok(see_other(format!(
            "/playlists/{}?err={}",
            id,
            crate::providers::encode_query("歌单没有可缓存的歌曲")
        )));
    }
    let quality = state.config.snapshot().download.default_quality;
    match enqueue_tracks(&state, &playlist, &playlist.tracks, quality, true).await {
        Ok(tasks) => Ok(see_other(format!(
            "/playlists/{}?msg={}",
            id,
            crate::providers::encode_query(&format!(
                "已加入缓存下载队列：{} 首（{}）",
                tasks.len(),
                quality.label()
            ))
        ))),
        Err(error) => Ok(see_other(format!(
            "/playlists/{}?err={}",
            id,
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/playlists/{playlist_id}/import-local")]
pub async fn import_local(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    match state.playlists.import_account_to_local(&id).await {
        Ok(playlist) => {
            state.playlist_files.notify_change();
            Ok(see_other(format!(
                "/playlists/{}?msg={}",
                playlist.id,
                crate::providers::encode_query("已导入为本地歌单，可直接下载")
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/playlists?tab=account&err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportLocalAllForm {
    #[serde(default)]
    pub platform: String,
}

#[route(POST "/playlists/import-local-all")]
pub async fn import_local_all(cx: &Cx, Form(form): Form<ImportLocalAllForm>) -> Result<SeeOther> {
    let state = app(cx);
    let platform = MusicPlatform::from_str(form.platform.trim()).ok();
    match state.playlists.import_all_account_playlists(platform).await {
        Ok((count, errors)) => {
            state.playlist_files.notify_change();
            if errors.is_empty() {
                Ok(see_other(format!(
                    "/playlists?tab=local&msg={}",
                    crate::providers::encode_query(&format!("已导入 {count} 个账号歌单到本地"))
                )))
            } else {
                Ok(see_other(format!(
                    "/playlists?tab=local&msg={}&err={}",
                    crate::providers::encode_query(&format!("已导入 {count} 个账号歌单")),
                    crate::providers::encode_query(&errors.join("；"))
                )))
            }
        }
        Err(error) => Ok(see_other(format!(
            "/playlists?tab=account&err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct CacheAllForm {
    #[serde(default)]
    pub platform: String,
}

#[route(POST "/playlists/cache-all")]
pub async fn cache_all(cx: &Cx, Form(form): Form<CacheAllForm>) -> Result<SeeOther> {
    let state = app(cx);
    let platform = match MusicPlatform::from_str(form.platform.trim()) {
        Ok(platform) => platform,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists?tab=account&err={}",
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    let playlists = match state
        .playlists
        .list(PlaylistOrigin::Account, Some(platform), 500)
        .await
    {
        Ok(playlists) => playlists,
        Err(error) => {
            return Ok(see_other(format!(
                "/playlists?tab=account&err={}",
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    let quality = state.config.snapshot().download.default_quality;
    let mut queued = 0usize;
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    for summary in playlists {
        match state.playlists.detail(&summary.id).await {
            Ok(playlist) if !playlist.tracks.is_empty() => {
                match enqueue_tracks(&state, &playlist, &playlist.tracks, quality, true).await {
                    Ok(tasks) => {
                        let skipped_tasks = tasks
                            .iter()
                            .filter(|task| {
                                matches!(task.status, crate::core::DownloadStatus::Skipped)
                            })
                            .count();
                        skipped += skipped_tasks;
                        queued += tasks.len() - skipped_tasks;
                    }
                    Err(error) => {
                        errors.push(format!("{}：{}", summary.name, error.user_message()))
                    }
                }
            }
            Ok(_) => {}
            Err(error) => errors.push(format!("{}：{}", summary.name, error.user_message())),
        }
    }
    let mut message = format!(
        "已把 {platform} 账号歌单加入缓存队列：{queued} 首（{}）",
        quality.label(),
        platform = platform.label()
    );
    if skipped > 0 {
        message.push_str(&format!("，跳过 {skipped} 首"));
    }
    if !errors.is_empty() {
        return Ok(see_other(format!(
            "/playlists?tab=account&msg={}&err={}",
            crate::providers::encode_query(&message),
            crate::providers::encode_query(&errors.join("；"))
        )));
    }
    Ok(see_other(format!(
        "/playlists?tab=account&msg={}",
        crate::providers::encode_query(&message)
    )))
}

#[route(POST "/playlists/{playlist_id}/delete")]
pub async fn delete(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = playlist_id(cx).to_string();
    match state.playlists.delete_imported(&id).await {
        Ok(true) => {
            state.playlist_files.notify_change();
            Ok(see_other("/playlists?tab=local&msg=本地歌单已删除"))
        }
        Ok(false) => Ok(see_other("/playlists?tab=local&err=歌单不存在")),
        Err(error) => Ok(see_other(format!(
            "/playlists?tab=local&err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::csv_playlist_name;

    #[test]
    fn csv_filename_becomes_playlist_name() {
        assert_eq!(csv_playlist_name("", "周杰伦精选.csv"), "周杰伦精选");
        assert_eq!(csv_playlist_name("", "我的歌单.CSV"), "我的歌单");
        assert_eq!(csv_playlist_name("", r"C:\music\通勤歌单.csv"), "通勤歌单");
    }

    #[test]
    fn manual_csv_name_wins() {
        assert_eq!(csv_playlist_name("自定义", "文件.csv"), "自定义");
        assert_eq!(csv_playlist_name("", "无扩展名"), "无扩展名");
    }
}
