//! System settings page.

use std::str::FromStr;

use serde::Deserialize;
use topcoat::{
    context::{context, Cx},
    router::{
        content::{Form, Html},
        error::{see_other, SeeOther},
        query_params, route,
    },
    Result,
};

use crate::{
    app::AppState,
    core::Quality,
    ui::{home::today_completed, render},
};

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct SettingsQuery {
    pub msg: Option<String>,
    pub err: Option<String>,
    pub fn_msg: Option<String>,
    pub fn_err: Option<String>,
    pub tab: Option<String>,
}

const SETTINGS_TABS: [&str; 6] = ["general", "sources", "cache", "library", "fn", "account"];

fn panel_active(current: &str, tab: &str) -> &'static str {
    if current == tab {
        " is-active"
    } else {
        ""
    }
}

fn savebar_hidden(current: &str, tab: &str) -> &'static str {
    if current == tab {
        ""
    } else {
        " hidden"
    }
}

fn yes_no(name: &str, value: bool) -> String {
    format!(
        r#"<select name="{name}"><option value="true"{}>开启</option><option value="false"{}>关闭</option></select>"#,
        if value { " selected" } else { "" },
        if value { "" } else { " selected" },
        name = render::attr(name)
    )
}

/// Settings card for GitHub Release version checks and automatic updates.
fn update_card(state: &AppState) -> String {
    let cfg = state.config.snapshot().update;
    let status = state.updates.status();
    let install_disabled = if status.can_install() {
        ""
    } else {
        " disabled"
    };
    let release_link = status
        .html_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .map(|url| {
            format!(
                r#"<a class="btn" href="{}" target="_blank" rel="noreferrer">打开发布页</a>"#,
                render::attr(url)
            )
        })
        .unwrap_or_default();
    let notes = if status.notes.trim().is_empty() {
        String::new()
    } else {
        format!(
            r#"<details style="margin-top:12px"><summary class="muted small">更新说明</summary><pre class="mono small" style="white-space:pre-wrap;margin:8px 0 0">{}</pre></details>"#,
            render::esc(&status.notes)
        )
    };
    format!(
        r#"<div class="card section" id="update" style="margin-top:20px">
  <h2>版本与更新</h2>
  <p class="muted small" style="margin:6px 0 0"><span class="badge">{stage}</span> {message}</p>
  {notes}
  <form method="post" action="/settings/update/check" class="actions" style="margin-top:14px">
    <button class="btn primary" type="submit">检查更新</button>
    <button class="btn" type="submit" formaction="/settings/update/install" onclick="return confirm('将下载最新版本、替换程序并重启服务，正在运行的任务会中断。继续？')"{disabled}>立即下载并更新</button>
    {release_link}
  </form>
  <form method="post" action="/settings/update" style="margin-top:16px">
    <div class="form-grid">
      <div><label class="field">自动检查更新</label>{auto_check}</div>
      <div><label class="field">自动更新（后台安装）</label>{auto_update}</div>
      <div><label class="field">检查间隔（小时）</label><input type="number" name="check_interval_hours" min="1" max="168" value="{interval}"></div>
      <div><label class="field">GitHub 仓库</label><input type="text" name="github_repo" value="{repo}" placeholder="tttq/flux_music"></div>
      <div><label class="field">加速渠道前缀</label><input type="text" name="accelerator" value="{accelerator}" placeholder="留空自动，如 https://gh-proxy.com/"></div>
    </div>
    <div class="actions" style="margin-top:14px"><button class="btn primary" type="submit">保存更新设置</button></div>
  </form>
</div>"#,
        stage = render::esc(status.stage.label()),
        message = render::esc(&status.message),
        notes = notes,
        disabled = install_disabled,
        release_link = release_link,
        auto_check = yes_no("auto_check", cfg.auto_check),
        auto_update = yes_no("auto_update", cfg.auto_update),
        interval = cfg.check_interval_hours,
        repo = render::attr(&cfg.github_repo),
        accelerator = render::attr(&cfg.accelerator),
    )
}

fn user_management_card(
    admin_name: &str,
    users: &[crate::storage::fn_music_repo::FnUser],
    load_error: Option<&str>,
) -> String {
    let mut rows = format!(
        r#"<div class="user-row">
  <div class="user-row-main"><strong>{name}</strong><span class="muted small">管理员 · 配置文件内置账号</span></div>
  <span class="pill ok">内置</span>
</div>"#,
        name = render::esc(admin_name)
    );
    if let Some(error) = load_error {
        rows.push_str(&format!(
            r#"<div class="alert error" style="margin:10px 0">读取用户列表失败：{}</div>"#,
            render::esc(error)
        ));
    }
    if users.is_empty() {
        rows.push_str(r#"<p class="muted small" style="margin:6px 0 0">还没有新增用户。</p>"#);
    } else {
        rows.push_str(
            &users
                .iter()
                .map(|user| {
                    let role = if user.role.eq_ignore_ascii_case("admin") {
                        "管理员"
                    } else {
                        "成员"
                    };
                    let nas = user
                        .trim_nas_username
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .map(|value| format!(" · 已绑定飞牛用户 {}", render::esc(value)))
                        .unwrap_or_default();
                    let role_member = if user.role.eq_ignore_ascii_case("admin") {
                        ""
                    } else {
                        " selected"
                    };
                    let role_admin = if user.role.eq_ignore_ascii_case("admin") {
                        " selected"
                    } else {
                        ""
                    };
                    format!(
                        r#"<div class="user-row">
  <div class="user-row-main">
    <strong>{name}</strong>
    <span class="muted small">{role}{nas}</span>
  </div>
  <div class="user-row-actions">
    <details class="user-edit">
      <summary class="btn small">编辑</summary>
      <form method="post" action="/settings/users/edit">
        <input type="hidden" name="guid" value="{guid}">
        <div class="form-grid">
          <div><label class="field">用户名</label><input type="text" name="name" value="{name_attr}" autocomplete="username" required></div>
          <div><label class="field">新密码</label><input type="password" name="password" minlength="8" autocomplete="new-password" placeholder="留空则保持原密码"></div>
          <div><label class="field">角色</label><select name="role"><option value="member"{role_member}>成员</option><option value="admin"{role_admin}>管理员</option></select></div>
          <div><label class="field">绑定飞牛用户名（可选）</label><input type="text" name="trim_nas_username" value="{nas_attr}" placeholder="飞牛账号用户名"></div>
        </div>
        <div class="actions" style="margin-top:10px"><button class="btn primary small" type="submit">保存修改</button></div>
      </form>
    </details>
    <form method="post" action="/settings/users/delete">
      <input type="hidden" name="guid" value="{guid}">
      <button class="btn danger small" type="submit">删除</button>
    </form>
  </div>
</div>"#,
                        name = render::esc(&user.name),
                        role = role,
                        nas = nas,
                        guid = render::attr(&user.guid),
                        name_attr = render::attr(&user.name),
                        nas_attr = render::attr(user.trim_nas_username.as_deref().unwrap_or("")),
                        role_member = role_member,
                        role_admin = role_admin,
                    )
                })
                .collect::<String>(),
        );
    }

    format!(
        r#"<div class="card section" style="margin-top:16px">
  <h2>用户管理</h2>
  <div class="user-list">{rows}</div>
  <form method="post" action="/settings/users/create" style="margin-top:16px">
    <div class="form-grid">
      <div><label class="field">用户名</label><input type="text" name="name" autocomplete="username" required placeholder="例如 alice"></div>
      <div><label class="field">密码</label><input type="password" name="password" minlength="8" autocomplete="new-password" placeholder="至少 8 位；仅绑定飞牛用户可留空"></div>
      <div><label class="field">角色</label><select name="role"><option value="member">成员</option><option value="admin">管理员</option></select></div>
      <div><label class="field">绑定飞牛用户名（可选）</label><input type="text" name="trim_nas_username" placeholder="飞牛账号用户名"></div>
    </div>
    <div class="actions" style="margin-top:14px"><button class="btn primary" type="submit">新增用户</button></div>
  </form>
</div>"#,
        rows = rows
    )
}

#[route(GET "/settings")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<SettingsQuery>(cx)?;
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let cfg = state.config.snapshot();
    let fn_detected_url = crate::config::fnos::default_music_url();
    let fn_host_value = if cfg.fn_music.host_url.trim().is_empty() {
        fn_detected_url.unwrap_or("").to_string()
    } else {
        cfg.fn_music.host_url.clone()
    };
    let (fn_server_badge_class, fn_server_badge_text) = if cfg.fn_music_server.enabled {
        ("ok", "运行中")
    } else {
        ("muted", "已关闭")
    };
    let fn_server_public = cfg.fn_music_server.public_url();
    let fn_server_fc_address = if fn_server_public.is_empty() {
        "https://&lt;FN ID&gt;.5ddd.cn/music".to_string()
    } else {
        render::esc(&fn_server_public)
    };
    let (cache_badge_class, cache_badge_text) = if cfg.playback_cache.enabled {
        ("ok", "已启用")
    } else {
        ("muted", "已关闭")
    };
    let cache_dir_value = if cfg.playback_cache.dir.trim().is_empty() {
        state.local_cache.root().display().to_string()
    } else {
        cfg.playback_cache.dir.clone()
    };
    let (users, user_error) = match crate::fn_music_api::session::repo(&state)
        .list_users()
        .await
    {
        Ok(users) => (users, None),
        Err(error) => (Vec::new(), Some(error.user_message())),
    };
    let user_management = user_management_card(&cfg.auth.username, &users, user_error.as_deref());

    let initial_tab = query
        .tab
        .as_deref()
        .filter(|tab| SETTINGS_TABS.contains(tab))
        .unwrap_or("general");
    let nav_items = SETTINGS_TABS
        .iter()
        .map(|tab| {
            let label = match *tab {
                "general" => "基础与存储",
                "sources" => "音源与网络",
                "cache" => "播放缓存",
                "library" => "音乐库",
                "fn" => "飞牛音乐",
                "account" => "账号与更新",
                _ => "基础与存储",
            };
            format!(
                r#"<a class="settings-nav-link" href="/settings?tab={tab}" data-settings-tab="{tab}" aria-selected="{selected}"><span class="settings-nav-dot"></span>{label}</a>"#,
                tab = tab,
                selected = if *tab == initial_tab { "true" } else { "false" },
                label = label
            )
        })
        .collect::<String>();

    let body = format!(
        r#"<div class="page-head">
  <div>
    <span class="eyebrow"><span class="eyebrow-dot"></span>实例配置</span>
    <h1>系统设置</h1>
    <div class="settings-summary">
      <span class="settings-chip">当前版本 <strong>v{version}</strong></span>
      <span class="settings-chip">音乐索引 <strong>{index_count} 首</strong></span>
      <span class="settings-chip">飞牛音乐服务 <strong>{fn_server_badge_text}</strong></span>
      <span class="settings-chip">播放缓存 <strong>{cache_badge_text}</strong></span>
    </div>
  </div>
</div>
{flash}
{fn_notice}
<div class="settings-shell">
<aside class="settings-nav" id="settings-nav" data-initial-tab="{initial_tab}" aria-label="设置分组">
{nav_items}
</aside>
<div class="settings-content">
<form id="settings-main" method="post" action="/settings">
<section class="settings-panel{general_active}" data-settings-panel="general">
<div class="settings-panel-head">
  <h2>基础与存储</h2>
</div>
<div class="settings-stack">
  <div class="card">
    <h2>服务与运行</h2>
    <div class="form-grid">
      <div><label class="field">监听地址</label><input type="text" name="bind_address" value="{bind}" required></div>
      <div><label class="field">时区</label><input type="text" name="timezone" value="{timezone}"></div>
      <div><label class="field">日志级别</label><input type="text" name="log_level" value="{log_level}" placeholder="info / debug"></div>
      <div><label class="field">加密密钥</label><input type="password" name="encrypt_key" value="{encrypt_key}"></div>
    </div>
  </div>
  <div class="card">
    <h2>下载与命名</h2>
    <div class="form-grid">
      <div><label class="field">并发任务数</label><input type="number" name="max_concurrent" min="1" max="32" value="{max_concurrent}"></div>
      <div><label class="field">默认音质</label><select name="default_quality">{quality_options}</select></div>
      <div><label class="field">单任务限速 KB/s（0 不限）</label><input type="number" name="max_speed_per_task" min="0" value="{max_speed_per_task}"></div>
      <div><label class="field">全局限速 KB/s（0 不限）</label><input type="number" name="global_speed_limit" min="0" value="{global_speed_limit}"></div>
      <div><label class="field">失败重试次数</label><input type="number" name="max_retries" min="0" max="10" value="{max_retries}"></div>
      <div><label class="field">归档容量上限 MB（0 不限）</label><input type="number" name="archive_max_mb" min="0" value="{archive_max_mb}"></div>
      <div class="full"><label class="field">目录模板</label><input type="text" name="directory_template" value="{directory_template}"></div>
      <div class="full"><label class="field">文件名模板（默认歌名）</label><input type="text" name="filename_template" value="{filename_template}" placeholder="{{title}}"></div>
    </div>
    <div class="form-grid" style="margin-top:12px">
      <div><label class="field">允许音质降级</label>{allow_downgrade_select}</div>
      <div><label class="field">跳过已存在文件</label>{skip_existing_select}</div>
      <div><label class="field">校验下载完整性</label>{verify_downloads_select}</div>
      <div><label class="field">清理非法字符</label>{sanitize_filename_select}</div>
    </div>
  </div>
</div>

<div class="card section">
  <div class="settings-group-title"><h3>路径</h3></div>
  <div class="form-grid">
    <div class="full"><label class="field">下载根目录（音乐库）</label><input type="text" name="download_root" value="{download_root}"></div>
    <div><label class="field">下载缓存目录（本机）</label><input type="text" name="download_cache_dir" value="{download_cache_dir}"></div>
    <div><label class="field">临时目录（旧版兼容）</label><input type="text" name="temp_dir" value="{temp_dir}"></div>
    <div><label class="field">数据目录</label><input type="text" name="data_dir" value="{data_dir}"></div>
    <div><label class="field">数据库文件</label><input type="text" name="database_path" value="{database_path}"></div>
    <div><label class="field">音源缓存目录</label><input type="text" name="source_cache_dir" value="{source_cache_dir}"></div>
    <div><label class="field">日志目录</label><input type="text" name="log_dir" value="{log_dir}"></div>
  </div>
  <div class="actions" style="margin-top:14px"><button class="btn" type="submit" formaction="/settings/reset-paths" formmethod="post" onclick="return confirm('将下载、临时、数据、缓存与日志路径恢复为默认值？')">恢复默认路径</button></div>
</div>
<div class="settings-savebar" data-settings-savebar{general_savebar_hidden}>
  <button class="btn primary" type="submit">保存基础设置</button>
</div>
</section>
<section class="settings-panel{sources_active}" data-settings-panel="sources">
<div class="settings-panel-head">
  <h2>音源与网络</h2>
</div>
<div class="settings-stack section" style="margin-top:0">
  <div class="card">
    <h2>音源仓库与健康测试</h2>
    <div class="form-grid">
      <div class="full"><label class="field">仓库地址</label><input type="text" name="repo_url" value="{repo_url}"></div>
      <div class="full"><label class="field">GitHub Token（可选）</label><input type="password" name="github_token" value="" autocomplete="off" placeholder="留空保持不变；匿名请求限流 60 次/小时"></div>
      <div><label class="field">更新 Cron</label><input type="text" name="update_cron" value="{update_cron}"></div>
      <div><label class="field">保留历史版本</label><input type="number" name="keep_versions" min="1" max="50" value="{keep_versions}"></div>
      <div><label class="field">测试超时（秒）</label><input type="number" name="test_timeout_secs" min="5" max="120" value="{test_timeout_secs}"></div>
      <div><label class="field">最少搜索结果数</label><input type="number" name="min_search_results" min="1" max="50" value="{min_search_results}"></div>
      <div><label class="field">连续失败暂停阈值</label><input type="number" name="max_consecutive_failures" min="1" max="20" value="{max_consecutive_failures}"></div>
      <div><label class="field">音源并行同步数</label><input type="number" name="max_concurrent_syncs" min="1" max="8" value="{max_concurrent_syncs}"></div>
    </div>
    <div class="form-grid" style="margin-top:12px">
      <div><label class="field">自动更新音源</label>{auto_update_select}</div>
      <div><label class="field">失败自动回滚</label>{auto_rollback_select}</div>
    </div>
  </div>
  <div class="card">
    <h2>网络</h2>
    <div class="form-grid">
      <div class="full"><label class="field">代理地址</label><input type="text" name="proxy" value="{proxy}" placeholder="http://127.0.0.1:7890"></div>
      <div><label class="field">请求超时（秒）</label><input type="number" name="request_timeout" min="1" max="300" value="{request_timeout}"></div>
      <div><label class="field">最小请求间隔（秒）</label><input type="number" step="0.1" name="min_request_interval" min="0" max="30" value="{min_request_interval}"></div>
    </div>
  </div>
</div>
<div class="settings-savebar" data-settings-savebar{sources_savebar_hidden}>
  <button class="btn primary" type="submit">保存音源与网络</button>
</div>
</section>
</form>

<section class="settings-panel{cache_active}" data-settings-panel="cache">
<div class="settings-panel-head">
  <h2>播放缓存</h2>
</div>
<div class="card section" id="playback-cache" style="margin-top:0">
  <h2>播放缓存 <span class="badge {cache_badge_class}">{cache_badge_text}</span></h2>
  <form method="post" action="/settings/playback-cache">
    <div class="form-grid">
      <div><label class="field">缓存开关</label>{cache_enabled_select}</div>
      <div><label class="field">缓存本地磁盘文件</label>{cache_local_select}</div>
      <div class="full"><label class="field">缓存目录</label><input type="text" name="cache_dir" value="{cache_dir}" placeholder="留空使用数据目录下的 library-cache"></div>
      <div><label class="field">缓存总上限 MB（0 不限）</label><input type="number" name="cache_max_mb" min="0" value="{cache_max_mb}"></div>
      <div><label class="field">分块大小 KB</label><input type="number" name="cache_chunk_kb" min="64" max="16384" value="{cache_chunk_kb}"></div>
      <div><label class="field">预读分块数</label><input type="number" name="cache_read_ahead" min="0" max="32" value="{cache_read_ahead}"></div>
    </div>
    <div class="actions" style="margin-top:14px">
      <button class="btn primary" type="submit">保存播放缓存</button>
      <button class="btn" type="submit" formaction="/settings/playback-cache/clear" onclick="return confirm('清空全部音乐播放缓存？不会删除音乐文件。继续？')">清空缓存</button>
    </div>
  </form>
</div>
</section>

<section class="settings-panel{library_active}" data-settings-panel="library">
<div class="settings-panel-head">
  <h2>音乐库</h2>
</div>
<div class="card section" style="margin-top:0">
  <h2>音乐索引与歌单文件</h2>
  <form method="post" class="actions">
    <button class="btn" type="submit" formaction="/settings/music-index/clear" onclick="return confirm('仅清除音乐索引，不会删除音频文件、歌单或下载任务。继续？')">清除音乐索引</button>
    <button class="btn" type="submit" formaction="/settings/music-index/rebuild" onclick="return confirm('将递归扫描下载根目录并重建全部音乐索引，可能需要一些时间。继续？')">扫描并重构音乐索引</button>
    <button class="btn" type="submit" formaction="/settings/playlists/sync">立即同步歌单文件</button>
  </form>
</div>
</section>

<section class="settings-panel{fn_active}" data-settings-panel="fn">
<div class="settings-panel-head">
  <h2>飞牛音乐</h2>
</div>
<div class="card section" id="fn-music-server" style="margin-top:0">
  <h2>飞牛音乐服务 <span class="badge {fn_server_badge_class}">{fn_server_badge_text}</span></h2>
  <form method="post" action="/settings/fn-music-server">
    <div class="form-grid">
      <div><label class="field">服务开关</label>{fn_server_enabled_select}</div>
      <div><label class="field">服务器名称</label><input type="text" name="fn_server_name" value="{fn_server_name}" placeholder="Flux Music"></div>
      <div><label class="field">飞牛账号一键登录</label>{fn_server_oauth_select}</div>
      <div><label class="field">飞牛登录页地址（可选）</label><input type="text" name="fn_server_nas_base_url" value="{fn_server_nas_base_url}" placeholder="https://&lt;FN ID&gt;.5ddd.cn"></div>
      <div class="full"><label class="field">手机端访问地址（可选）</label><input type="text" name="fn_server_public_url" value="{fn_server_public_url}" placeholder="https://&lt;FN ID&gt;.5ddd.cn/music"></div>
    </div>
    <div class="actions" style="margin-top:14px"><button class="btn primary" type="submit">保存飞牛音乐服务</button></div>
  </form>
  <div class="settings-connection-grid">
    <div class="settings-connection"><span>局域网连接</span><code>http://&lt;NAS 地址&gt;:3080</code></div>
    <div class="settings-connection"><span>FN Connect 连接</span><code>{fn_server_fc_address}</code></div>
    <div class="settings-connection"><span>官方 App 兼容入口</span><code>http://&lt;NAS 地址&gt;:5666/music</code></div>
    <div class="settings-connection"><span>兼容 socket</span><code>/var/run/trim_music.socket</code></div>
  </div>
</div>

<div class="card section" id="fn-music" style="margin-top:14px">
  <h2>可选：旧版歌单同步</h2>
  <form method="post" action="/settings/fn-music">
    <div class="form-grid">
      <div><label class="field">启用同步</label>{fn_enabled_select}</div>
      <div><label class="field">自动同步</label>{fn_auto_sync_select}</div>
      <div class="full"><label class="field">飞牛音乐地址</label><input type="text" name="fn_music_host_url" value="{fn_host_url}" placeholder="http://NAS:5666"></div>
      <div><label class="field">飞牛账号</label><input type="text" name="fn_music_username" value="{fn_username}" autocomplete="username"></div>
      <div><label class="field">飞牛密码（留空不修改）</label><input type="password" name="fn_music_password" autocomplete="current-password" placeholder="已保存则留空"></div>
      <div><label class="field">自动同步间隔（分钟）</label><input type="number" name="fn_music_interval" min="1" max="1440" value="{fn_interval}"></div>
      <div><label class="field">忽略 HTTPS 证书错误</label>{fn_invalid_certs_select}</div>
    </div>
    <div class="actions" style="margin-top:14px">
      <button class="btn primary" type="submit">保存飞牛设置</button>
      <button class="btn" type="submit" formaction="/settings/fn-music/test" formmethod="post">测试连接</button>
      <button class="btn" type="submit" formaction="/settings/fn-music/sync" formmethod="post" onclick="return confirm('立即把本地歌单同步到飞牛音乐？')">立即同步歌单</button>
    </div>
  </form>
</div>
</section>

<section class="settings-panel{account_active}" data-settings-panel="account">
<div class="settings-panel-head">
  <h2>账号与更新</h2>
</div>
<div class="card section" style="margin-top:0">
  <h2>登录账号</h2>
  <form method="post" action="/settings/auth">
    <div class="form-grid">
      <div><label class="field">当前密码</label><input type="password" name="current_password" autocomplete="current-password" required></div>
      <div><label class="field">登录账号</label><input type="text" name="username" value="{auth_username}" autocomplete="username" required></div>
      <div><label class="field">新密码（留空则不修改）</label><input id="settings-new-password" type="password" name="new_password" minlength="8" autocomplete="new-password" placeholder="至少 8 个字符"></div>
      <div><label class="field">确认新密码</label><input id="settings-confirm-password" type="password" name="confirm_password" minlength="8" autocomplete="new-password"></div>
    </div>
    <div class="actions" style="margin-top:14px">
      <button class="btn primary" type="submit">更新账号密码</button>
      <button class="btn" type="button" onclick="fillSettingsPassword()">生成随机密码</button>
    </div>
  </form>
  <form method="post" action="/logout" style="margin-top:14px">
    <button class="btn danger" type="submit">退出登录</button>
  </form>
</div>
{user_management}
{update_card}
</section>
</div>
</div>
<script>
(function () {{
  var nav = document.getElementById('settings-nav');
  if (!nav) return;
  var buttons = Array.prototype.slice.call(nav.querySelectorAll('[data-settings-tab]'));
  var panels = Array.prototype.slice.call(document.querySelectorAll('[data-settings-panel]'));
  var savebars = Array.prototype.slice.call(document.querySelectorAll('[data-settings-savebar]'));
  function activate(id, remember) {{
    if (!panels.some(function (panel) {{ return panel.dataset.settingsPanel === id; }})) id = 'general';
    buttons.forEach(function (button) {{
      button.setAttribute('aria-selected', button.dataset.settingsTab === id ? 'true' : 'false');
    }});
    panels.forEach(function (panel) {{
      panel.classList.toggle('is-active', panel.dataset.settingsPanel === id);
    }});
    savebars.forEach(function (bar) {{
      bar.hidden = !(id === 'general' || id === 'sources');
    }});
    if (remember) {{
      try {{ localStorage.setItem('flux-music-settings-tab', id); }} catch (_) {{}}
      if (history.replaceState) history.replaceState(null, '', '#' + id);
    }}
  }}
  buttons.forEach(function (button) {{
    button.addEventListener('click', function (event) {{
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
      event.preventDefault();
      activate(button.dataset.settingsTab, true);
    }});
  }});
  var serverTab = nav.getAttribute('data-initial-tab') || 'general';
  var initial = '';
  if (/[?&]tab=/.test(location.search)) {{
    initial = serverTab;
  }} else if (location.hash) {{
    initial = location.hash.slice(1);
  }} else {{
    try {{ initial = localStorage.getItem('flux-music-settings-tab') || serverTab; }} catch (_) {{ initial = serverTab; }}
  }}
  activate(initial, false);
}})();
function fillSettingsPassword() {{
  var chars = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*()-_=+';
  var bytes = new Uint32Array(40);
  crypto.getRandomValues(bytes);
  var value = '';
  for (var i = 0; i < bytes.length; i++) value += chars[bytes[i] % chars.length];
  var password = document.getElementById('settings-new-password');
  var confirm = document.getElementById('settings-confirm-password');
  if (password) {{ password.value = value; password.type = 'text'; password.focus(); password.select(); }}
  if (confirm) confirm.value = value;
}}
</script>"#,
        version = crate::app::APP_VERSION,
        initial_tab = initial_tab,
        nav_items = nav_items,
        general_active = panel_active(initial_tab, "general"),
        sources_active = panel_active(initial_tab, "sources"),
        cache_active = panel_active(initial_tab, "cache"),
        library_active = panel_active(initial_tab, "library"),
        fn_active = panel_active(initial_tab, "fn"),
        account_active = panel_active(initial_tab, "account"),
        general_savebar_hidden = savebar_hidden(initial_tab, "general"),
        sources_savebar_hidden = savebar_hidden(initial_tab, "sources"),
        auth_username = render::attr(&cfg.auth.username),
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        fn_notice = render::side_notice(query.fn_msg.as_deref(), query.fn_err.as_deref()),
        bind = render::attr(&cfg.basic.bind_address),
        timezone = render::attr(&cfg.basic.timezone),
        log_level = render::attr(&cfg.basic.log_level),
        encrypt_key = render::attr(&cfg.basic.encrypt_key),
        max_concurrent = cfg.download.max_concurrent,
        quality_options = render::quality_options(cfg.download.default_quality),
        max_speed_per_task = cfg.download.max_speed_per_task,
        global_speed_limit = cfg.download.global_speed_limit,
        max_retries = cfg.download.max_retries,
        archive_max_mb = cfg.download.archive_max_mb,
        directory_template = render::attr(&cfg.naming.directory_template),
        filename_template = render::attr(&cfg.naming.filename_template),
        allow_downgrade_select = yes_no("allow_downgrade", cfg.download.allow_downgrade),
        skip_existing_select = yes_no("skip_existing", cfg.download.skip_existing),
        verify_downloads_select = yes_no("verify_downloads", cfg.download.verify_downloads),
        sanitize_filename_select = yes_no("sanitize_filename", cfg.naming.sanitize_filename),
        download_root = render::attr(&cfg.paths.download_root),
        download_cache_dir = render::attr(&cfg.paths.download_cache_dir),
        temp_dir = render::attr(&cfg.paths.temp_dir),
        data_dir = render::attr(&cfg.paths.data_dir),
        database_path = render::attr(&cfg.paths.database_path),
        source_cache_dir = render::attr(&cfg.paths.source_cache_dir),
        log_dir = render::attr(&cfg.paths.log_dir),
        repo_url = render::attr(&cfg.source_repo.repo_url),
        update_cron = render::attr(&cfg.source_repo.update_cron),
        keep_versions = cfg.source_repo.keep_versions,
        test_timeout_secs = cfg.source_repo.test_timeout_secs,
        min_search_results = cfg.source_repo.min_search_results,
        max_consecutive_failures = cfg.source_repo.max_consecutive_failures,
        max_concurrent_syncs = cfg.source_repo.max_concurrent_syncs,
        auto_update_select = yes_no("auto_update", cfg.source_repo.auto_update),
        auto_rollback_select = yes_no("auto_rollback", cfg.source_repo.auto_rollback),
        proxy = render::attr(&cfg.network.proxy),
        request_timeout = cfg.network.request_timeout,
        min_request_interval = cfg.network.min_request_interval,
        index_count = state.music_index.count(),
        fn_enabled_select = yes_no("fn_music_enabled", cfg.fn_music.enabled),
        fn_auto_sync_select = yes_no("fn_music_auto_sync", cfg.fn_music.auto_sync),
        fn_invalid_certs_select = yes_no(
            "fn_music_accept_invalid_certs",
            cfg.fn_music.accept_invalid_certs
        ),
        fn_server_badge_class = fn_server_badge_class,
        fn_server_badge_text = fn_server_badge_text,
        fn_server_enabled_select = yes_no("fn_server_enabled", cfg.fn_music_server.enabled),
        fn_server_oauth_select = yes_no("fn_server_nas_oauth", cfg.fn_music_server.nas_oauth),
        fn_server_name = render::attr(&cfg.fn_music_server.server_name),
        fn_server_public_url = render::attr(&cfg.fn_music_server.public_url),
        fn_server_nas_base_url = render::attr(&cfg.fn_music_server.nas_base_url),
        fn_server_fc_address = fn_server_fc_address,
        cache_badge_class = cache_badge_class,
        cache_badge_text = cache_badge_text,
        cache_enabled_select = yes_no("cache_enabled", cfg.playback_cache.enabled),
        cache_local_select = yes_no("cache_local_files", cfg.playback_cache.cache_local_files),
        cache_dir = render::attr(&cache_dir_value),
        cache_max_mb = cfg.playback_cache.max_size_mb,
        cache_chunk_kb = cfg.playback_cache.chunk_size_kb,
        cache_read_ahead = cfg.playback_cache.read_ahead_chunks,
        fn_host_url = render::attr(&fn_host_value),
        fn_username = render::attr(&cfg.fn_music.username),
        fn_interval = cfg.fn_music.sync_interval_minutes,
        user_management = user_management,
        update_card = update_card(&state),
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "系统设置",
        "/settings",
        &body,
    )))
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsForm {
    pub bind_address: Option<String>,
    pub timezone: Option<String>,
    pub log_level: Option<String>,
    pub encrypt_key: Option<String>,
    pub max_concurrent: Option<u32>,
    pub max_speed_per_task: Option<u64>,
    pub global_speed_limit: Option<u64>,
    pub default_quality: Option<String>,
    pub max_retries: Option<u32>,
    pub archive_max_mb: Option<u64>,
    pub directory_template: Option<String>,
    pub filename_template: Option<String>,
    pub allow_downgrade: Option<String>,
    pub skip_existing: Option<String>,
    pub verify_downloads: Option<String>,
    pub sanitize_filename: Option<String>,
    pub download_root: Option<String>,
    pub download_cache_dir: Option<String>,
    pub temp_dir: Option<String>,
    pub data_dir: Option<String>,
    pub database_path: Option<String>,
    pub source_cache_dir: Option<String>,
    pub log_dir: Option<String>,
    pub repo_url: Option<String>,
    pub github_token: Option<String>,
    pub update_cron: Option<String>,
    pub keep_versions: Option<u32>,
    pub test_timeout_secs: Option<u64>,
    pub min_search_results: Option<usize>,
    pub max_consecutive_failures: Option<u32>,
    pub max_concurrent_syncs: Option<usize>,
    pub auto_update: Option<String>,
    pub auto_rollback: Option<String>,
    pub proxy: Option<String>,
    pub request_timeout: Option<u64>,
    pub min_request_interval: Option<f64>,
}

fn flag(value: &Option<String>) -> Option<bool> {
    value.as_deref().map(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "on" | "yes"
        )
    })
}

#[route(POST "/settings")]
pub async fn save(cx: &Cx, Form(form): Form<SettingsForm>) -> Result<SeeOther> {
    let state = app(cx);
    let mut cfg = state.config.snapshot();

    if let Some(value) = form.bind_address.filter(|value| !value.trim().is_empty()) {
        cfg.basic.bind_address = value.trim().to_string();
    }
    if let Some(value) = form.timezone.filter(|value| !value.trim().is_empty()) {
        cfg.basic.timezone = value.trim().to_string();
    }
    if let Some(value) = form.log_level.filter(|value| !value.trim().is_empty()) {
        cfg.basic.log_level = value.trim().to_string();
    }
    if let Some(value) = form.encrypt_key.filter(|value| !value.trim().is_empty()) {
        cfg.basic.encrypt_key = value;
    }
    if let Some(value) = form.max_concurrent {
        cfg.download.max_concurrent = value.clamp(1, 64);
    }
    if let Some(value) = form.max_speed_per_task {
        cfg.download.max_speed_per_task = value;
    }
    if let Some(value) = form.global_speed_limit {
        cfg.download.global_speed_limit = value;
    }
    if let Some(value) = form.default_quality.as_deref() {
        if let Ok(quality) = Quality::from_str(value) {
            cfg.download.default_quality = quality;
        }
    }
    if let Some(value) = form.max_retries {
        cfg.download.max_retries = value.min(20);
    }
    if let Some(value) = form.archive_max_mb {
        cfg.download.archive_max_mb = value;
    }
    if let Some(value) = flag(&form.allow_downgrade) {
        cfg.download.allow_downgrade = value;
    }
    if let Some(value) = flag(&form.skip_existing) {
        cfg.download.skip_existing = value;
    }
    if let Some(value) = flag(&form.verify_downloads) {
        cfg.download.verify_downloads = value;
    }
    if let Some(value) = flag(&form.sanitize_filename) {
        cfg.naming.sanitize_filename = value;
    }
    if let Some(value) = form.directory_template {
        cfg.naming.directory_template = value;
    }
    if let Some(value) = form.filename_template {
        cfg.naming.filename_template = value;
    }
    if let Some(value) = form.download_root.filter(|value| !value.trim().is_empty()) {
        cfg.paths.download_root = value.trim().to_string();
    }
    if let Some(value) = form
        .download_cache_dir
        .filter(|value| !value.trim().is_empty())
    {
        cfg.paths.download_cache_dir = value.trim().to_string();
    }
    if let Some(value) = form.temp_dir.filter(|value| !value.trim().is_empty()) {
        cfg.paths.temp_dir = value.trim().to_string();
    }
    if let Some(value) = form.data_dir.filter(|value| !value.trim().is_empty()) {
        cfg.paths.data_dir = value.trim().to_string();
    }
    if let Some(value) = form.database_path.filter(|value| !value.trim().is_empty()) {
        cfg.paths.database_path = value.trim().to_string();
    }
    if let Some(value) = form
        .source_cache_dir
        .filter(|value| !value.trim().is_empty())
    {
        cfg.paths.source_cache_dir = value.trim().to_string();
    }
    if let Some(value) = form.log_dir.filter(|value| !value.trim().is_empty()) {
        cfg.paths.log_dir = value.trim().to_string();
    }
    if let Some(value) = form.repo_url.filter(|value| !value.trim().is_empty()) {
        cfg.source_repo.repo_url = value.trim().to_string();
    }
    if let Some(value) = form.github_token.filter(|value| !value.trim().is_empty()) {
        cfg.source_repo.github_token = value.trim().to_string();
    }
    if let Some(value) = form.update_cron.filter(|value| !value.trim().is_empty()) {
        if crate::scheduler::cron_utils::validate_cron(&value).is_err() {
            return Ok(see_other(format!(
                "/settings?err={}",
                crate::providers::encode_query("音源更新 Cron 表达式无效")
            )));
        }
        cfg.source_repo.update_cron = value.trim().to_string();
    }
    if let Some(value) = form.keep_versions {
        cfg.source_repo.keep_versions = value.clamp(1, 100);
    }
    if let Some(value) = form.test_timeout_secs {
        cfg.source_repo.test_timeout_secs = value.clamp(5, 300);
    }
    if let Some(value) = form.min_search_results {
        cfg.source_repo.min_search_results = value.clamp(1, 100);
    }
    if let Some(value) = form.max_consecutive_failures {
        cfg.source_repo.max_consecutive_failures = value.clamp(1, 50);
    }
    if let Some(value) = form.max_concurrent_syncs {
        cfg.source_repo.max_concurrent_syncs = value.clamp(1, 8);
    }
    if let Some(value) = flag(&form.auto_update) {
        cfg.source_repo.auto_update = value;
    }
    if let Some(value) = flag(&form.auto_rollback) {
        cfg.source_repo.auto_rollback = value;
    }
    if let Some(value) = form.proxy {
        cfg.network.proxy = value.trim().to_string();
    }
    if let Some(value) = form.request_timeout {
        cfg.network.request_timeout = value.clamp(1, 300);
    }
    if let Some(value) = form.min_request_interval {
        cfg.network.min_request_interval = value.clamp(0.0, 60.0);
    }

    match state.config.replace(cfg) {
        Ok(notes) => {
            if let Err(error) = state.cron.reload().await {
                tracing::warn!(%error, "重新加载定时任务失败");
            }
            let mut message = "设置已保存".to_string();
            if !notes.is_empty() {
                message.push('；');
                message.push_str(&notes.join("；"));
            }
            Ok(see_other(format!(
                "/settings?msg={}",
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/reset-paths")]
pub async fn reset_paths(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let mut cfg = state.config.snapshot();
    cfg.paths = crate::config::app_config::AppConfig::default().paths;
    match state.config.replace(cfg) {
        Ok(_) => Ok(see_other("/settings?msg=路径已恢复默认值，重启后完全生效")),
        Err(error) => Ok(see_other(format!(
            "/settings?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/music-index/clear")]
pub async fn clear_music_index(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.music_index.clear().await {
        Ok(removed) => {
            state.metadata_cache.clear();
            state.playlist_files.notify_change();
            let message = format!("已清除音乐索引 {removed} 条；音频文件和歌单均未删除");
            Ok(see_other(format!(
                "/settings?msg={}",
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/music-index/rebuild")]
pub async fn rebuild_music_index(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let root = match state.config.resolved_paths() {
        Ok(paths) => paths.download_root,
        Err(error) => {
            return Ok(see_other(format!(
                "/settings?err={}",
                crate::providers::encode_query(&error.user_message())
            )))
        }
    };
    match state.music_index.rebuild(&root).await {
        Ok(report) => {
            state.metadata_cache.clear();
            state.playlist_files.notify_change();
            let mut message = report.summary();
            if !report.error_samples.is_empty() {
                message.push_str("；示例：");
                message.push_str(&report.error_samples.join("；"));
            }
            Ok(see_other(format!(
                "/settings?msg={}",
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/playlists/sync")]
pub async fn sync_playlists(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.playlist_files.sync_all().await {
        Ok(report) => {
            let mut message = format!(
                "已同步 {} 个歌单：写入 {} 个，未变化 {} 个，导出 {} 首，缺失 {} 首",
                report.playlists,
                report.written,
                report.unchanged,
                report.exported_tracks,
                report.missing_tracks
            );
            if report.removed > 0 {
                message.push_str(&format!("，清理旧文件 {} 个", report.removed));
            }
            if !report.errors.is_empty() {
                message.push_str("；部分失败：");
                message.push_str(&report.errors.join("；"));
            }
            Ok(see_other(format!(
                "/settings?msg={}",
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct FnMusicForm {
    pub fn_music_enabled: Option<String>,
    pub fn_music_auto_sync: Option<String>,
    pub fn_music_accept_invalid_certs: Option<String>,
    pub fn_music_host_url: Option<String>,
    pub fn_music_username: Option<String>,
    pub fn_music_password: Option<String>,
    pub fn_music_interval: Option<u64>,
}

async fn save_fn_music_form(
    state: &AppState,
    form: FnMusicForm,
) -> std::result::Result<(), String> {
    let mut cfg = state.config.snapshot();
    if let Some(value) = flag(&form.fn_music_enabled) {
        cfg.fn_music.enabled = value;
    }
    if let Some(value) = flag(&form.fn_music_auto_sync) {
        cfg.fn_music.auto_sync = value;
    }
    if let Some(value) = flag(&form.fn_music_accept_invalid_certs) {
        cfg.fn_music.accept_invalid_certs = value;
    }
    if let Some(value) = form.fn_music_host_url {
        cfg.fn_music.host_url = value.trim().to_string();
    }
    if let Some(value) = form.fn_music_username {
        cfg.fn_music.username = value.trim().to_string();
    }
    if let Some(value) = form.fn_music_password.filter(|value| !value.is_empty()) {
        cfg.fn_music.password = value;
    }
    if let Some(value) = form.fn_music_interval {
        cfg.fn_music.sync_interval_minutes = value.clamp(1, 1440);
    }
    state
        .config
        .replace(cfg)
        .map(|_| ())
        .map_err(|error| error.user_message())
}

#[derive(Debug, Default, Deserialize)]
pub struct PlaybackCacheForm {
    pub cache_enabled: Option<String>,
    pub cache_local_files: Option<String>,
    pub cache_dir: Option<String>,
    pub cache_max_mb: Option<u64>,
    pub cache_chunk_kb: Option<u64>,
    pub cache_read_ahead: Option<u64>,
}

#[route(POST "/settings/playback-cache")]
pub async fn save_playback_cache(cx: &Cx, Form(form): Form<PlaybackCacheForm>) -> Result<SeeOther> {
    let state = app(cx);
    let mut cfg = state.config.snapshot();
    if let Some(value) = flag(&form.cache_enabled) {
        cfg.playback_cache.enabled = value;
    }
    if let Some(value) = flag(&form.cache_local_files) {
        cfg.playback_cache.cache_local_files = value;
    }
    if let Some(value) = form.cache_dir {
        cfg.playback_cache.dir = value.trim().to_string();
    }
    if let Some(value) = form.cache_max_mb {
        cfg.playback_cache.max_size_mb = value;
    }
    if let Some(value) = form.cache_chunk_kb {
        cfg.playback_cache.chunk_size_kb = value.clamp(64, 16 * 1024);
    }
    if let Some(value) = form.cache_read_ahead {
        cfg.playback_cache.read_ahead_chunks = value.min(32);
    }
    match state.config.replace(cfg) {
        Ok(_) => {
            state
                .local_cache
                .set_enabled(state.config.snapshot().playback_cache.enabled);
            Ok(see_other(
                "/settings?fn_msg=播放缓存设置已保存；缓存目录、分块大小与预读数量在重启后生效",
            ))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/playback-cache/clear")]
pub async fn clear_playback_cache(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.local_cache.clear().await {
        Ok(()) => Ok(see_other("/settings?fn_msg=播放缓存已清空")),
        Err(error) => Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/fn-music")]
pub async fn save_fn_music(cx: &Cx, Form(form): Form<FnMusicForm>) -> Result<SeeOther> {
    let state = app(cx);
    match save_fn_music_form(&state, form).await {
        Ok(()) => Ok(see_other("/settings?fn_msg=飞牛音乐设置已保存")),
        Err(error) => Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error)
        ))),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct FnMusicServerForm {
    pub fn_server_enabled: Option<String>,
    pub fn_server_nas_oauth: Option<String>,
    pub fn_server_name: Option<String>,
    pub fn_server_nas_base_url: Option<String>,
    pub fn_server_public_url: Option<String>,
}

/// 校验并规范化手机端/飞牛登录页使用的 HTTP(S) 地址。
fn normalize_http_url(value: &str) -> std::result::Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    if value.chars().any(char::is_whitespace) {
        return Err("地址不能包含空格".to_string());
    }
    let lower = value.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("地址需要以 http:// 或 https:// 开头".to_string());
    }
    Ok(value.trim_end_matches('/').to_string())
}

#[route(POST "/settings/fn-music-server")]
pub async fn save_fn_music_server(
    cx: &Cx,
    Form(form): Form<FnMusicServerForm>,
) -> Result<SeeOther> {
    let state = app(cx);
    let mut cfg = state.config.snapshot();

    if let Some(value) = flag(&form.fn_server_enabled) {
        cfg.fn_music_server.enabled = value;
    }
    if let Some(value) = flag(&form.fn_server_nas_oauth) {
        cfg.fn_music_server.nas_oauth = value;
    }
    if let Some(value) = form.fn_server_name {
        let value = value.trim();
        if !value.is_empty() {
            cfg.fn_music_server.server_name = value.to_string();
        }
    }
    if let Some(value) = form.fn_server_nas_base_url {
        match normalize_http_url(&value) {
            Ok(value) => cfg.fn_music_server.nas_base_url = value,
            Err(error) => {
                return Ok(see_other(format!(
                    "/settings?fn_err={}",
                    crate::providers::encode_query(&error)
                )))
            }
        }
    }
    if let Some(value) = form.fn_server_public_url {
        match normalize_http_url(&value) {
            Ok(value) => cfg.fn_music_server.public_url = value,
            Err(error) => {
                return Ok(see_other(format!(
                    "/settings?fn_err={}",
                    crate::providers::encode_query(&error)
                )))
            }
        }
    }

    match state.config.replace(cfg) {
        Ok(_) => Ok(see_other("/settings?fn_msg=飞牛音乐服务设置已保存")),
        Err(error) => Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/fn-music/test")]
pub async fn test_fn_music(cx: &Cx, Form(form): Form<FnMusicForm>) -> Result<SeeOther> {
    let state = app(cx);
    if let Err(error) = save_fn_music_form(&state, form).await {
        return Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error)
        )));
    }
    match crate::library::FnMusicService::test_settings(&state.config.snapshot().fn_music).await {
        Ok(report) => Ok(see_other(format!(
            "/settings?fn_msg={}",
            crate::providers::encode_query(&format!(
                "飞牛音乐连接成功：可见 {} 个歌单、{} 首曲目",
                report.playlists, report.tracks
            ))
        ))),
        Err(error) => Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/fn-music/sync")]
pub async fn sync_fn_music(cx: &Cx, Form(form): Form<FnMusicForm>) -> Result<SeeOther> {
    let state = app(cx);
    if let Err(error) = save_fn_music_form(&state, form).await {
        return Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error)
        )));
    }
    match state.fn_music.sync_all().await {
        Ok(report) => {
            let mut message = report.summary();
            if !report.errors.is_empty() {
                message.push('；');
                message.push_str(&report.errors.join("；"));
            }
            Ok(see_other(format!(
                "/settings?fn_msg={}",
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?fn_err={}",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateForm {
    pub auto_check: Option<String>,
    pub auto_update: Option<String>,
    pub check_interval_hours: Option<u64>,
    pub github_repo: Option<String>,
    pub accelerator: Option<String>,
}

/// Saves the `[update]` section.  Enabling automatic updates also triggers an
/// immediate check so the user does not have to wait for the next poll.
#[route(POST "/settings/update")]
pub async fn save_update(cx: &Cx, Form(form): Form<UpdateForm>) -> Result<SeeOther> {
    let state = app(cx);
    let mut cfg = state.config.snapshot();
    if let Some(value) = flag(&form.auto_check) {
        cfg.update.auto_check = value;
    }
    if let Some(value) = flag(&form.auto_update) {
        cfg.update.auto_update = value;
    }
    if let Some(value) = form.check_interval_hours {
        cfg.update.check_interval_hours = value.clamp(1, 168);
    }
    if let Some(value) = form.github_repo {
        let value = value.trim().to_string();
        if !value.is_empty() {
            cfg.update.github_repo = value;
        }
    }
    // 表单里的空值会被解析成 `None`，这里统一按“清空 = 用内置加速列表”处理。
    cfg.update.accelerator = form
        .accelerator
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    let auto_update = cfg.update.auto_update;
    match state.config.replace(cfg) {
        Ok(_) => {
            if auto_update {
                let updates = state.updates.clone();
                tokio::spawn(async move {
                    match updates.check().await {
                        Ok(status) if status.can_install() => {
                            if let Err(error) = updates.install().await {
                                tracing::warn!(%error, "自动更新失败");
                            }
                        }
                        Ok(_) => {}
                        Err(error) => tracing::warn!(%error, "检查更新失败"),
                    }
                });
            }
            Ok(see_other("/settings?msg=更新设置已保存#update"))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?err={}#update",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/update/check")]
pub async fn check_update(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    match state.updates.check().await {
        Ok(status) => {
            let message = format!("检查完成：{} · {}", status.stage.label(), status.message);
            Ok(see_other(format!(
                "/settings?msg={}#update",
                crate::providers::encode_query(&message)
            )))
        }
        Err(error) => Ok(see_other(format!(
            "/settings?err={}#update",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

/// Downloads and installs the newest release in the background so the HTTP
/// response is delivered before the process restarts.
#[derive(Debug, Deserialize)]
pub struct UserCreateForm {
    pub name: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub trim_nas_username: String,
}

#[route(POST "/settings/users/create")]
pub async fn create_user(cx: &Cx, Form(form): Form<UserCreateForm>) -> Result<SeeOther> {
    let state = app(cx);
    let name = form.name.trim().to_string();
    let password = form.password.trim().to_string();
    let nas_username = form.trim_nas_username.trim().to_string();
    let cfg = state.config.snapshot();
    if name.is_empty() {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("用户名不能为空")
        )));
    }
    if name.eq_ignore_ascii_case(&cfg.auth.username) {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("该用户名是管理员账号，不能重复新增")
        )));
    }
    let repo = crate::fn_music_api::session::repo(&state);
    if repo.user_by_name(&name).await?.is_some() {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("用户名已存在")
        )));
    }
    if password.is_empty() && nas_username.is_empty() {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("请填写密码，或填写飞牛用户名用于绑定")
        )));
    }
    if !password.is_empty() {
        if let Some(problem) = crate::config::app_config::AuthConfig::password_problem(&password) {
            return Ok(see_other(format!(
                "/settings?err={}#account",
                crate::providers::encode_query(&problem)
            )));
        }
    }
    let mut user = crate::storage::fn_music_repo::FnUser::new(
        &name,
        &password,
        if form.role.eq_ignore_ascii_case("admin") {
            "admin"
        } else {
            "member"
        },
    );
    user.trim_nas_username = (!nas_username.is_empty()).then_some(nas_username);
    if let Err(error) = repo.upsert_user(&user).await {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query(&format!("新增用户失败：{}", error.user_message()))
        )));
    }
    Ok(see_other(format!(
        "/settings?msg={}#account",
        crate::providers::encode_query(&format!("已新增用户 {name}"))
    )))
}

#[derive(Debug, Deserialize)]
pub struct UserEditForm {
    pub guid: String,
    pub name: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub trim_nas_username: String,
}

#[route(POST "/settings/users/edit")]
pub async fn edit_user(cx: &Cx, Form(form): Form<UserEditForm>) -> Result<SeeOther> {
    let state = app(cx);
    let repo = crate::fn_music_api::session::repo(&state);
    let cfg = state.config.snapshot();
    let Some(existing) = repo.user_by_guid(&form.guid).await? else {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("用户不存在或已被删除")
        )));
    };
    let name = form.name.trim().to_string();
    let password = form.password.trim().to_string();
    let nas_username = form.trim_nas_username.trim().to_string();
    if name.is_empty() {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("用户名不能为空")
        )));
    }
    if name.eq_ignore_ascii_case(&cfg.auth.username) {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("该用户名是管理员账号，不能占用")
        )));
    }
    if let Some(other) = repo.user_by_name(&name).await? {
        if other.guid != existing.guid {
            return Ok(see_other(format!(
                "/settings?err={}#account",
                crate::providers::encode_query("用户名已存在")
            )));
        }
    }
    if !password.is_empty() {
        if let Some(problem) = crate::config::app_config::AuthConfig::password_problem(&password) {
            return Ok(see_other(format!(
                "/settings?err={}#account",
                crate::providers::encode_query(&problem)
            )));
        }
    }
    match repo
        .update_user(
            &existing.guid,
            &name,
            (!password.is_empty()).then_some(password.as_str()),
            if form.role.eq_ignore_ascii_case("admin") {
                "admin"
            } else {
                "member"
            },
            (!nas_username.is_empty()).then_some(nas_username.as_str()),
        )
        .await
    {
        Ok(_) => Ok(see_other(format!(
            "/settings?msg={}#account",
            crate::providers::encode_query(&format!("已保存用户 {name}"))
        ))),
        Err(error) => Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query(&format!("保存用户失败：{}", error.user_message()))
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct UserDeleteForm {
    pub guid: String,
}

#[route(POST "/settings/users/delete")]
pub async fn delete_user(cx: &Cx, Form(form): Form<UserDeleteForm>) -> Result<SeeOther> {
    let state = app(cx);
    let cfg = state.config.snapshot();
    if form.guid == crate::fn_music_api::session::local_user_guid(&cfg.auth.username) {
        return Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("不能删除配置文件里的管理员账号")
        )));
    }
    match crate::fn_music_api::session::repo(&state)
        .delete_user(&form.guid)
        .await
    {
        Ok(true) => Ok(see_other(format!(
            "/settings?msg={}#account",
            crate::providers::encode_query("已删除用户")
        ))),
        Ok(false) => Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query("用户不存在")
        ))),
        Err(error) => Ok(see_other(format!(
            "/settings?err={}#account",
            crate::providers::encode_query(&error.user_message())
        ))),
    }
}

#[route(POST "/settings/update/install")]
pub async fn install_update(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    if !state.updates.status().can_install() {
        if let Err(error) = state.updates.check().await {
            return Ok(see_other(format!(
                "/settings?err={}#update",
                crate::providers::encode_query(&error.user_message())
            )));
        }
    }
    let status = state.updates.status();
    if !status.can_install() {
        return Ok(see_other(format!(
            "/settings?msg={}#update",
            crate::providers::encode_query(&status.message)
        )));
    }
    let updates = state.updates.clone();
    tokio::spawn(async move {
        if let Err(error) = updates.install().await {
            tracing::warn!(%error, "手动更新失败");
        }
    });
    Ok(see_other(
        "/settings?msg=已开始后台下载新版本，完成后会自动重启服务#update",
    ))
}

#[cfg(test)]
mod tests {
    use super::normalize_http_url;

    #[test]
    fn accepts_and_trims_http_urls() {
        assert_eq!(
            normalize_http_url(" https://abc.5ddd.com/flux-music/ ").unwrap(),
            "https://abc.5ddd.com/flux-music"
        );
        assert_eq!(
            normalize_http_url("http://192.168.1.3:3080").unwrap(),
            "http://192.168.1.3:3080"
        );
        assert_eq!(normalize_http_url("   ").unwrap(), "");
    }

    #[test]
    fn rejects_invalid_urls() {
        assert!(normalize_http_url("abc.5ddd.com/flux-music").is_err());
        assert!(normalize_http_url("https://a b").is_err());
    }
}
