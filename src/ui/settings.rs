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
    let latest = status.latest.clone().unwrap_or_else(|| "—".to_string());
    let checked = status
        .checked_at
        .clone()
        .map(|time| format!("上次检查：{time}"))
        .unwrap_or_else(|| "尚未检查更新".to_string());
    let hint = if status.supported {
        "更新检查和安装包默认先走国内加速节点，全部失败后才直连 GitHub。开启自动更新后，后台检查到更高版本会直接下载、校验并替换程序，随后自动重启（服务约中断 1 分钟）。"
    } else {
        "更新检查和安装包默认先走国内加速节点，全部失败后才直连 GitHub。飞牛 fnOS、Docker 等由平台管理的部署不支持进程内自更新，请下载新安装包或拉取新镜像。"
    };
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
  <p class="sub">版本号以 GitHub Release 的 tag 为准。当前 <span class="mono">v{current}</span>，最新 <span class="mono">v{latest}</span> · {checked}</p>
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
    <p class="muted small" style="margin:10px 0 0">{hint}</p>
  </form>
</div>"#,
        current = render::esc(&status.current),
        latest = render::esc(&latest),
        checked = render::esc(&checked),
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
        hint = render::esc(hint),
    )
}

#[route(GET "/settings")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<SettingsQuery>(cx)?;
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let cfg = state.config.snapshot();
    let config_path = state.config.config_path().display().to_string();
    let resolved = state.config.resolved_paths().ok();
    let fn_detected_url = crate::config::fnos::default_music_url();
    let fn_host_value = if cfg.fn_music.host_url.trim().is_empty() {
        fn_detected_url.unwrap_or("").to_string()
    } else {
        cfg.fn_music.host_url.clone()
    };
    let fn_host_hint = if fn_detected_url.is_some() {
        if cfg.fn_music.host_url.trim().is_empty() {
            "已检测到飞牛系统：留空将自动使用本机地址 http://127.0.0.1:5666。"
        } else {
            "当前运行在飞牛系统；清空此栏后会自动使用本机地址 http://127.0.0.1:5666。"
        }
    } else {
        "当前不是飞牛系统，请手动填写飞牛音乐地址。"
    };

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>实例配置</span><h1>系统设置</h1><p>配置文件：<span class="mono">{config_path}</span>。保存后立即写入 TOML 并热加载可热更的配置。</p></div>
</div>
{flash}
{fn_notice}
<form method="post" action="/settings">
<div class="grid cols-2">
  <div class="card">
    <h2>基础设置</h2><p class="sub">监听地址、时区与日志。</p>
    <div class="form-grid">
      <div><label class="field">监听地址</label><input type="text" name="bind_address" value="{bind}" required></div>
      <div><label class="field">时区</label><input type="text" name="timezone" value="{timezone}"></div>
      <div><label class="field">日志级别</label><input type="text" name="log_level" value="{log_level}" placeholder="info / debug"></div>
      <div><label class="field">加密密钥</label><input type="password" name="encrypt_key" value="{encrypt_key}"></div>
    </div>
  </div>
  <div class="card">
    <h2>下载与命名</h2><p class="sub">并发、分片、限速与目录模板。</p>
    <div class="form-grid">
      <div><label class="field">并发任务数</label><input type="number" name="max_concurrent" min="1" max="32" value="{max_concurrent}"><div class="muted small" style="margin-top:4px">1-32；修改后新任务立即生效，单曲会并行探测多个音源</div></div>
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
  <h2>路径</h2><p class="sub">支持相对路径与 <span class="mono">${{ENV}}</span> 变量；相对路径基于配置文件所在目录。</p>
  <div class="form-grid">
    <div><label class="field">下载根目录</label><input type="text" name="download_root" value="{download_root}"></div>
    <div><label class="field">下载缓存目录（本机）</label><input type="text" name="download_cache_dir" value="{download_cache_dir}"></div>
    <div><label class="field">临时目录（旧版兼容）</label><input type="text" name="temp_dir" value="{temp_dir}"></div>
    <div><label class="field">数据目录</label><input type="text" name="data_dir" value="{data_dir}"></div>
    <div><label class="field">数据库文件</label><input type="text" name="database_path" value="{database_path}"></div>
    <div><label class="field">音源缓存目录</label><input type="text" name="source_cache_dir" value="{source_cache_dir}"></div>
    <div><label class="field">日志目录</label><input type="text" name="log_dir" value="{log_dir}"></div>
  </div>
  <div class="muted small" style="margin-top:10px">实际解析：下载 <span class="mono">{resolved_download}</span> · 数据库 <span class="mono">{resolved_db}</span></div>
  <div class="actions" style="margin-top:14px"><button class="btn" type="submit" formaction="/settings/reset-paths" formmethod="post" onclick="return confirm('将下载、临时、数据、缓存与日志路径恢复为默认值？')">恢复默认路径</button></div>
</div>

<div class="grid cols-2 section">
  <div class="card">
    <h2>音源仓库与健康测试</h2><p class="sub">pdone/lx-music-source 同步策略。</p>
    <div class="form-grid">
      <div class="full"><label class="field">仓库地址</label><input type="text" name="repo_url" value="{repo_url}"></div>
      <div class="full"><label class="field">GitHub Token（可选）</label><input type="password" name="github_token" value="" autocomplete="off" placeholder="留空保持不变；匿名请求限流 60 次/小时"><div class="muted small" style="margin-top:4px">配置后目录与版本请求走认证接口（5000 次/小时），只保存在本机 config.toml；同步会优先读取仓库 README 的音源清单，无需靠 API。</div></div>
      <div><label class="field">更新 Cron</label><input type="text" name="update_cron" value="{update_cron}"></div>
      <div><label class="field">保留历史版本</label><input type="number" name="keep_versions" min="1" max="50" value="{keep_versions}"></div>
      <div><label class="field">测试超时（秒）</label><input type="number" name="test_timeout_secs" min="5" max="120" value="{test_timeout_secs}"></div>
      <div><label class="field">最少搜索结果数</label><input type="number" name="min_search_results" min="1" max="50" value="{min_search_results}"></div>
      <div><label class="field">连续失败暂停阈值</label><input type="number" name="max_consecutive_failures" min="1" max="20" value="{max_consecutive_failures}"></div>
      <div><label class="field">音源并行同步数</label><input type="number" name="max_concurrent_syncs" min="1" max="8" value="{max_concurrent_syncs}"><div class="muted small" style="margin-top:4px">1-8，默认 4；并行下载并健康检查</div></div>
    </div>
    <div class="form-grid" style="margin-top:12px">
      <div><label class="field">自动更新音源</label>{auto_update_select}</div>
      <div><label class="field">失败自动回滚</label>{auto_rollback_select}</div>
    </div>
  </div>
  <div class="card">
    <h2>网络</h2><p class="sub">代理、超时与请求节流。</p>
    <div class="form-grid">
      <div class="full"><label class="field">代理地址</label><input type="text" name="proxy" value="{proxy}" placeholder="http://127.0.0.1:7890"></div>
      <div><label class="field">请求超时（秒）</label><input type="number" name="request_timeout" min="1" max="300" value="{request_timeout}"></div>
      <div><label class="field">最小请求间隔（秒）</label><input type="number" step="0.1" name="min_request_interval" min="0" max="30" value="{min_request_interval}"></div>
    </div>
  </div>
</div>

<div class="actions" style="margin-top:20px">
  <button class="btn primary">保存设置</button>
  <span class="muted small">修改监听地址、数据库路径、日志级别或加密密钥后需要重启服务。</span>
</div>
</form>

{update_card}

<div class="card section" style="margin-top:20px">
  <h2>音乐索引与歌单文件</h2>
  <p class="sub">索引按“歌曲 + 音质”记录已完成文件，下载前命中会直接完成任务。歌单文件默认写入音乐库的 <span class="mono">{playlist_dir}</span> 目录，供飞牛音乐、Navidrome、Jellyfin 扫描。</p>
  <p>当前索引：<strong>{index_count}</strong> 首。下载缓存：<span class="mono">{resolved_cache}</span></p>
  <form method="post" class="actions">
    <button class="btn" type="submit" formaction="/settings/music-index/clear" onclick="return confirm('仅清除音乐索引，不会删除音频文件、歌单或下载任务。继续？')">清除音乐索引</button>
    <button class="btn" type="submit" formaction="/settings/music-index/rebuild" onclick="return confirm('将递归扫描下载根目录并重建全部音乐索引，可能需要一些时间。继续？')">扫描并重构音乐索引</button>
    <button class="btn" type="submit" formaction="/settings/playlists/sync">立即同步歌单文件</button>
  </form>
  <p class="muted small" style="margin:10px 0 0">重构只读取音频元数据；可识别 FLAC、MP3、M4A、AAC、OGG、OPUS、WAV、APE 等格式，并跳过 <span class="mono">Playlists</span>、隐藏目录和 <span class="mono">.part</span> 临时文件。</p>
</div>

<div class="card section" id="fn-music" style="margin-top:20px">
  <h2>飞牛音乐歌单同步</h2>
  <p class="sub">飞牛音乐不会自动扫描音乐库里的 <span class="mono">.m3u</span> 文件。启用后 Flux Music 会通过飞牛音乐自己的 API 创建并更新歌单，下载完成后的本地歌单可自动出现在飞牛音乐中。</p>
  <form method="post" action="/settings/fn-music">
    <div class="form-grid">
      <div><label class="field">启用同步</label>{fn_enabled_select}</div>
      <div><label class="field">自动同步</label>{fn_auto_sync_select}</div>
      <div class="full"><label class="field">飞牛音乐地址</label><input type="text" name="fn_music_host_url" value="{fn_host_url}" placeholder="http://NAS:5666"><div class="muted small" style="margin-top:4px">{fn_host_hint}</div></div>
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
    <p class="muted small" style="margin:10px 0 0">地址可填 <span class="mono">http://NAS:5666</span>、<span class="mono">http://NAS:5666/music</span> 或完整 API 地址。首次同步会新建歌单；同名歌单已存在时使用“歌单名 · Flux Music”，不会覆盖你手动创建的歌单。</p>
  </form>
</div>

<div class="card section" style="margin-top:20px">
  <h2>登录账号</h2>
  <p class="sub">当前账号：<span class="mono">{auth_username}</span>。修改后所有已登录设备都需要重新登录。</p>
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
    <p class="muted small" style="margin:10px 0 0">密码至少 8 位。修改成功后当前会话会退出，请使用新账号密码重新登录。</p>
  </form>
  <form method="post" action="/logout" style="margin-top:14px">
    <button class="btn danger" type="submit">退出登录</button>
  </form>
</div>
<script>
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
        config_path = render::esc(&config_path),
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
        resolved_download = render::esc(
            &resolved
                .as_ref()
                .map(|paths| paths.download_root.to_string_lossy().to_string())
                .unwrap_or_else(|| "—".to_string())
        ),
        resolved_db = render::esc(
            &resolved
                .as_ref()
                .map(|paths| paths.database_path.to_string_lossy().to_string())
                .unwrap_or_else(|| "—".to_string())
        ),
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
        playlist_dir = crate::library::playlists::PLAYLIST_DIR,
        resolved_cache = render::esc(
            &resolved
                .as_ref()
                .map(|paths| paths.download_cache_dir.to_string_lossy().to_string())
                .unwrap_or_else(|| "—".to_string())
        ),
        fn_enabled_select = yes_no("fn_music_enabled", cfg.fn_music.enabled),
        fn_auto_sync_select = yes_no("fn_music_auto_sync", cfg.fn_music.auto_sync),
        fn_invalid_certs_select = yes_no(
            "fn_music_accept_invalid_certs",
            cfg.fn_music.accept_invalid_certs
        ),
        fn_host_url = render::attr(&fn_host_value),
        fn_host_hint = render::esc(fn_host_hint),
        fn_username = render::attr(&cfg.fn_music.username),
        fn_interval = cfg.fn_music.sync_interval_minutes,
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
