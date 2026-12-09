//! 音乐搜索页：本地音乐库 + QQ/网易云/LX 全源在线搜索。

use serde::Deserialize;
use topcoat::{
    context::{context, Cx},
    htmx::hx_request,
    router::{
        content::{Form, Html},
        query_params, route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::{MusicPlatform, PlaylistOrigin, PlaylistSummary, Quality, SavedPlaylist, Track},
    download_engine::task_scheduler::EnqueueOptions,
    fn_music_api::library::{self, track_guid},
    ui::{home::today_completed, render},
};

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub platform: Option<String>,
    pub quality: Option<String>,
    pub mode: Option<String>,
    pub partial: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchDownloadForm {
    #[serde(default)]
    pub track: String,
    #[serde(default)]
    pub quality: String,
}

fn default_quality(state: &AppState) -> Quality {
    state.config.snapshot().download.default_quality
}

fn selected_quality(raw: Option<&str>, state: &AppState) -> Quality {
    raw.and_then(|value| value.parse::<Quality>().ok())
        .unwrap_or_else(|| default_quality(state))
}

fn selected_platform(raw: Option<&str>) -> MusicPlatform {
    raw.and_then(|value| value.parse::<MusicPlatform>().ok())
        .unwrap_or(MusicPlatform::QQMusic)
}

fn selected_mode(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim) {
        Some("playlist") | Some("playlists") | Some("歌单") => "playlist",
        _ => "track",
    }
}

fn playlist_cover(url: Option<&str>, class: &str) -> String {
    match url.filter(|url| !url.trim().is_empty()) {
        Some(url) => format!(
            r#"<img class="{class}" src="{url}" alt="" referrerpolicy="no-referrer" loading="lazy">"#,
            class = class,
            url = render::attr(url)
        ),
        None => format!(
            r#"<span class="{class} playlist-cover-fallback"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/></svg></span>"#,
            class = class
        ),
    }
}

fn local_playlist_card(playlist: &SavedPlaylist) -> String {
    let count = playlist.track_count.max(playlist.tracks.len() as u32);
    let count_label = if count == 0 {
        "待同步".to_string()
    } else {
        format!("{count} 首")
    };
    let creator = if playlist.creator.trim().is_empty() {
        "未知创建者".to_string()
    } else {
        render::esc(&playlist.creator)
    };
    format!(
        r#"<div class="playlist-card-wrap"><a class="playlist-card" href="/playlists/{id}">
  <div class="playlist-cover-wrap">{cover}</div>
  <div class="playlist-card-body">
    <div class="playlist-card-top"><span class="badge">{platform}</span><span class="badge muted">{origin}</span></div>
    <h3>{name}</h3>
    <p>{creator} · {count_label}</p>
  </div>
</a></div>"#,
        id = render::attr(&playlist.id),
        cover = playlist_cover(playlist.cover_url.as_deref(), "playlist-cover"),
        platform = playlist.platform.label(),
        origin = playlist.origin.label(),
        name = render::esc(&playlist.name),
        creator = creator,
        count_label = count_label,
    )
}

fn online_playlist_card(playlist: &PlaylistSummary) -> String {
    let creator = if playlist.creator.trim().is_empty() {
        "未知创建者".to_string()
    } else {
        render::esc(&playlist.creator)
    };
    let count = if playlist.track_count == 0 {
        "曲目数待读取".to_string()
    } else {
        format!("{} 首", playlist.track_count)
    };
    let reference = format!("{}:{}", playlist.platform.key(), playlist.id);
    format!(
        r#"<div class="playlist-card-wrap"><div class="playlist-card">
  <div class="playlist-cover-wrap">{cover}</div>
  <div class="playlist-card-body">
    <div class="playlist-card-top"><span class="badge">{platform}</span><span class="badge muted">{count}</span></div>
    <h3>{name}</h3>
    <p>{creator}</p>
    <form method="post" action="/playlists/import" class="inline-form" style="margin-top:4px">
      <input type="hidden" name="input" value="{reference}">
      <button class="btn primary small" type="submit">导入歌单</button>
    </form>
  </div>
</div></div>"#,
        cover = playlist_cover(playlist.cover_url.as_deref(), "playlist-cover"),
        platform = playlist.platform.label(),
        count = count,
        name = render::esc(&playlist.name),
        creator = creator,
        reference = render::attr(&reference),
    )
}

fn playlist_platform_options(selected: MusicPlatform) -> String {
    MusicPlatform::account_platforms()
        .into_iter()
        .map(|platform| {
            format!(
                r#"<option value="{}"{}>{}</option>"#,
                platform.key(),
                if platform == selected {
                    " selected"
                } else {
                    ""
                },
                platform.label()
            )
        })
        .collect()
}

fn search_href(mode: &str, keyword: &str, platform: MusicPlatform, quality: Quality) -> String {
    format!(
        "/search?mode={mode}&q={}&platform={}&quality={}",
        crate::providers::encode_query(keyword),
        platform.key(),
        quality.key()
    )
}

fn mode_tabs(active: &str, keyword: &str, platform: MusicPlatform, quality: Quality) -> String {
    format!(
        r#"<div class="tabs search-tabs">
  <a class="tab{}" href="{}">单曲</a>
  <a class="tab{}" href="{}">歌单</a>
</div>"#,
        if active == "track" { " active" } else { "" },
        render::attr(&search_href("track", keyword, platform, quality)),
        if active == "playlist" { " active" } else { "" },
        render::attr(&search_href("playlist", keyword, platform, quality)),
    )
}

#[route(GET "/search")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<SearchQuery>(cx)?;
    let partial_request = hx_request(cx) || query.partial.as_deref() == Some("1");
    let keyword = query.q.clone().unwrap_or_default().trim().to_string();
    let mode = selected_mode(query.mode.as_deref());
    let requested_platform = selected_platform(query.platform.as_deref());
    let platform = if mode == "playlist" && requested_platform == MusicPlatform::Lx {
        MusicPlatform::QQMusic
    } else {
        requested_platform
    };
    let quality = selected_quality(query.quality.as_deref(), &state);
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let indexed = state.music_index.count();
    let local_playlists = if mode == "playlist" && !keyword.is_empty() {
        let mut lists = state
            .playlists
            .list(PlaylistOrigin::Imported, None, 500)
            .await
            .unwrap_or_default();
        lists.extend(
            state
                .playlists
                .list(PlaylistOrigin::Account, None, 500)
                .await
                .unwrap_or_default(),
        );
        let needle = keyword.to_lowercase();
        lists.retain(|playlist| playlist.name.to_lowercase().contains(&needle));
        lists.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then(left.platform.key().cmp(right.platform.key()))
        });
        lists.truncate(24);
        lists
    } else {
        Vec::new()
    };
    let (total, mut hits) = state.music_index.count_and_page_where(
        |entry| library::matches_keyword(entry, &keyword),
        0,
        150,
    );
    hits.sort_by(|left, right| {
        left.title
            .to_lowercase()
            .cmp(&right.title.to_lowercase())
            .then(left.artist.cmp(&right.artist))
    });
    let rows = hits
        .iter()
        .take(150)
        .enumerate()
        .map(|(index, entry)| {
            let guid = track_guid(&entry.path);
            let cover = format!("/api/v1/static/cover?coverId={guid}");
            let mut track = Track::new(
                &guid,
                MusicPlatform::Lx,
                entry.title.clone(),
                entry.artist.clone(),
            );
            track.album = entry.album.clone();
            track.duration_secs = entry.duration_secs;
            track.qualities = vec![entry.quality];
            track.cover_url = Some(cover.clone());
            let track_json = serde_json::to_string(&track).unwrap_or_default();
            let duration_text = format!(
                "{}:{:02}",
                entry.duration_secs / 60,
                entry.duration_secs % 60
            );
            format!(
                r#"<tr data-track="{track}" data-local-guid="{guid}" data-title="{title}" data-artist="{artist}" data-cover="{cover}" data-duration="{duration}">
<td><button class="track-play" type="button" data-index="{index}" title="播放并缓存">▶</button></td>
<td><strong>{title_text}</strong><div class="muted small mono">{path}</div></td>
<td>{artist_text}</td>
<td>{album_text}</td>
<td class="muted small">{quality} · {duration_text}</td>
</tr>"#,
                track = render::attr(&track_json),
                guid = guid,
                title = render::attr(&entry.title),
                artist = render::attr(&entry.artist),
                cover = render::attr(&cover),
                duration = entry.duration_secs,
                index = index,
                title_text = render::esc(&entry.title),
                artist_text = render::esc(&entry.artist),
                album_text = render::esc(&entry.album),
                path = render::esc(&entry.path),
                quality = entry.quality.label(),
                duration_text = duration_text,
            )
        })
        .collect::<String>();

    let local_results = if mode == "playlist" {
        if keyword.is_empty() {
            render::empty_state(
                "输入歌单名",
                "可以搜索本地歌单，也可以搜索 QQ 音乐 / 网易云音乐在线歌单。",
            )
        } else if local_playlists.is_empty() {
            render::empty_state(
                &format!("本地没有找到歌单“{}”", keyword),
                "下方是在线歌单搜索结果，可直接导入；也可以换一个歌单名试试。",
            )
        } else {
            let cards = local_playlists
                .iter()
                .map(local_playlist_card)
                .collect::<String>();
            format!(
                r#"<div class="section-title"><h2>本地歌单</h2><span class="muted small">共 {} 个</span></div>
<div class="playlist-grid">{cards}</div>"#,
                local_playlists.len()
            )
        }
    } else if keyword.is_empty() {
        if indexed == 0 {
            render::empty_state(
                "音乐库索引为空",
                "当前索引是 0 首。先到“设置 → 音乐库”点“重建索引”，完成后再搜索。",
            )
        } else {
            render::empty_state("输入歌曲名、艺术家或专辑", "例如“晴天”“周杰伦”或“叶惠美”。")
        }
    } else if total == 0 {
        if indexed == 0 {
            render::empty_state(
                "音乐库索引为空",
                "当前索引是 0 首，搜索不到任何歌曲。先到“设置 → 音乐库”点“重建索引”。",
            )
        } else {
            render::empty_state(
                &format!("本地音乐库没有找到“{}”", keyword),
                "可以看上面的在线搜索结果，点 ▶ 在线播放，或直接下载；也可以换一个歌曲名、作者名、专辑名。",
            )
        }
    } else {
        format!(
            r#"<div class="section-title"><h2>本地音乐库</h2><span class="muted small">共 {total} 首{more}</span></div>
<table data-playlist-id="search"><thead><tr><th></th><th>歌曲</th><th>艺术家</th><th>专辑</th><th>规格</th></tr></thead><tbody>{rows}</tbody></table>"#,
            more = if total > 150 {
                "，显示前 150 首"
            } else {
                ""
            }
        )
    };

    let online_section = if keyword.is_empty() {
        String::new()
    } else if mode == "playlist" {
        match state
            .providers
            .search_playlists(platform, &keyword, 1, 20)
            .await
        {
            Ok(playlists) if playlists.is_empty() => {
                r#"<div class="section-title"><h2>在线歌单</h2></div><div class="alert">没有找到在线歌单。换一个歌单名或平台试试。</div>"#.to_string()
            }
            Ok(playlists) => {
                let cards = playlists
                    .iter()
                    .map(online_playlist_card)
                    .collect::<String>();
                format!(
                    r#"<div class="section-title"><h2>在线歌单</h2><span class="muted small">共 {} 个 · 优先搜索 {}，无结果时跨平台兜底；导入后可播放和下载</span></div>
<div class="playlist-grid">{cards}</div>"#,
                    playlists.len(),
                    platform.label()
                )
            }
            Err(error) => format!(
                r#"<div class="section-title"><h2>在线歌单</h2></div><div class="alert error">在线歌单搜索失败：{}</div>"#,
                render::esc(&error.user_message())
            ),
        }
    } else {
        match state.providers.search(platform, &keyword, 1, 30).await {
            Ok(tracks) if tracks.is_empty() => format!(
                r#"<div class="section-title"><h2>在线搜索 · {platform}</h2></div><div class="alert">没有找到在线歌曲。换一个关键词或平台试试。</div>"#,
                platform = platform.label()
            ),
            Ok(tracks) => {
                let rows = tracks
                    .iter()
                    .enumerate()
                    .map(|(index, track)| {
                        let track_json = serde_json::to_string(track).unwrap_or_default();
                        let qualities = track
                            .qualities
                            .iter()
                            .map(|quality| quality.label())
                            .collect::<Vec<_>>()
                            .join(" / ");
                        let duration_text = format!(
                            "{}:{:02}",
                            track.duration_secs / 60,
                            track.duration_secs % 60
                        );
                        format!(
                            r##"<tr>
<td class="track-index"><button class="track-play" type="button" data-track-json="{track}" aria-label="在线播放 {title_text}">▶</button><span class="mono">{index}</span></td>
<td><strong>{title}</strong><div class="muted small">{album}</div></td>
<td>{artist}</td>
<td class="muted small">{duration_text}</td>
<td class="muted small">{qualities}</td>
<td><form method="post" action="/search/download" hx-post="/search/download" hx-target="#search-download-result" hx-swap="innerHTML">
<input type="hidden" name="track" value="{track}">
<input type="hidden" name="quality" value="{quality}">
<button class="btn primary small" type="submit">下载</button>
</form></td>
</tr>"##,
                            index = index + 1,
                            title = render::esc(&track.title),
                            title_text = render::esc(&track.title),
                            album = render::esc(&track.album),
                            artist = render::esc(&track.artist),
                            duration_text = duration_text,
                            qualities = render::esc(&qualities),
                            track = render::attr(&track_json),
                            quality = quality.key(),
                        )
                    })
                    .collect::<String>();
                format!(
                    r#"<div class="section-title"><h2>在线搜索 · {platform}</h2><span class="muted small">共 {count} 首，点 ▶ 直接在线播放，点“下载”加入任务</span></div>
<table><thead><tr><th>#</th><th>歌曲</th><th>艺术家</th><th>时长</th><th>可用音质</th><th></th></tr></thead><tbody>{rows}</tbody></table>"#,
                    platform = platform.label(),
                    count = tracks.len(),
                    rows = rows
                )
            }
            Err(error) => format!(
                r#"<div class="section-title"><h2>在线搜索 · {platform}</h2></div><div class="alert error">在线搜索失败：{error}</div>"#,
                platform = platform.label(),
                error = render::esc(&error.user_message())
            ),
        }
    };

    let ordered_results = if mode == "playlist" {
        format!("{local_results}{online_section}")
    } else {
        format!("{online_section}{local_results}")
    };
    let results = format!(
        r#"<div id="search-results" class="search-results">
<div id="search-download-result"></div>
{ordered_results}
</div>"#
    );

    // Topcoat 局部加载：HTMX 搜索只回传结果区，避免每次输入都重绘整个页面。
    if partial_request {
        return Ok(Html(results));
    }

    let playlist_mode = mode == "playlist";
    let page_title = if playlist_mode {
        "搜索歌单"
    } else {
        "搜索音乐"
    };
    let placeholder = if playlist_mode {
        "歌单名 / 创建者"
    } else {
        "歌曲名 / 艺术家 / 专辑"
    };
    let platform_options = if playlist_mode {
        playlist_platform_options(platform)
    } else {
        render::platform_options(platform)
    };
    let quality_field = if playlist_mode {
        String::new()
    } else {
        format!(
            r#"<select name="quality" aria-label="目标音质">{}</select>"#,
            render::quality_options(quality)
        )
    };
    let scope = if playlist_mode {
        format!(
            r#"<span class="badge muted">本地匹配 {local_count} 个</span>
    <span class="badge busy">{platform} 在线</span>"#,
            local_count = local_playlists.len(),
            platform = platform.label()
        )
    } else {
        format!(
            r#"<span class="badge muted">本地索引 {indexed} 首</span>
    <span class="badge busy">{platform} 在线</span>"#,
            platform = platform.label()
        )
    };

    let mut body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>媒体库</span><h1>{page_title}</h1></div>
</div>
<div class="card search-card">
  {tabs}
  <form method="get" action="/search" class="search-form" hx-get="/search" hx-target='#search-results' hx-swap="outerHTML" hx-vals='{{"partial":"1"}}' hx-sync="this:replace" hx-indicator='#search-loading'>
    <input type="hidden" name="mode" value="{mode}">
    <label class="search-input-wrap">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>
      <input type="search" name="q" value="{keyword}" placeholder="{placeholder}" autofocus aria-label="搜索关键词">
    </label>
    <select name="platform" aria-label="搜索平台">{platform_options}</select>
    {quality_field}
    <button class="btn primary" type="submit">搜索</button>
    <span id="search-loading" class="htmx-indicator search-loading">搜索中…</span>
  </form>
  <div class="search-scope">
    {scope}
  </div>
  {results}
</div>"#,
        page_title = page_title,
        tabs = mode_tabs(mode, &keyword, platform, quality),
        mode = mode,
        keyword = render::attr(&keyword),
        placeholder = placeholder,
        platform_options = platform_options,
        quality_field = quality_field,
        scope = scope,
        results = results
    );
    body.push_str(
        r#"<script>
(function () {
  var form = document.querySelector('.search-form');
  var input = form && form.querySelector('input[name="q"]');
  if (!form || !input) return;
  var timer = null;
  var composing = false;
  function submitSearch() {
    if (composing) return;
    clearTimeout(timer);
    if (form.requestSubmit) form.requestSubmit(); else form.submit();
  }
  function schedule() {
    if (composing) return;
    clearTimeout(timer);
    timer = setTimeout(submitSearch, 650);
  }
  function syncUrl() {
    var data = new FormData(form);
    data.delete('partial');
    var params = new URLSearchParams(data);
    var next = form.action + (params.toString() ? '?' + params.toString() : '');
    if (location.pathname + location.search !== next) history.replaceState(null, '', next);
  }
  document.body.addEventListener('htmx:afterRequest', function (event) {
    if (event.target === form && event.detail && event.detail.successful) syncUrl();
  });
  input.addEventListener('compositionstart', function () { composing = true; });
  input.addEventListener('compositionend', function () { composing = false; schedule(); });
  input.addEventListener('input', schedule);
  form.querySelectorAll('select').forEach(function (select) {
    select.addEventListener('change', submitSearch);
  });
})();
</script>"#,
    );

    Ok(Html(render::shell(
        &state, &stats, today, page_title, "/search", &body,
    )))
}

/// 在线搜索结果里的单曲下载：把搜索结果携带的 Track 直接入队。
#[route(POST "/search/download")]
pub async fn download(cx: &Cx, Form(form): Form<SearchDownloadForm>) -> Result<Html<String>> {
    let state = app(cx);
    let track = match serde_json::from_str::<Track>(&form.track) {
        Ok(track) => track,
        Err(_) => {
            return Ok(Html(
                r#"<div class="alert error">下载参数不完整，请重新搜索后再试。</div>"#.to_string(),
            ))
        }
    };
    let quality = selected_quality(Some(&form.quality), &state);
    match state
        .engine
        .enqueue(
            &[track],
            EnqueueOptions {
                playlist_name: "在线搜索".to_string(),
                quality,
                custom_dir: None,
                start: true,
            },
        )
        .await
    {
        Ok(tasks) => {
            let queued = tasks
                .iter()
                .filter(|task| !matches!(task.status, crate::core::DownloadStatus::Skipped))
                .count();
            let skipped = tasks.len().saturating_sub(queued);
            Ok(Html(format!(
                r#"<div class="alert success">已加入下载任务 {queued} 首，跳过已存在 {skipped} 首。<a href="/tasks">查看进度 →</a></div>"#
            )))
        }
        Err(error) => Ok(Html(format!(
            r#"<div class="alert error">创建下载任务失败：{}</div>"#,
            render::esc(&error.user_message())
        ))),
    }
}
