//! Shared HTML rendering helpers for the Topcoat SSR pages.

use crate::{
    app::AppState,
    core::{DownloadStatus, MusicPlatform, Quality, TaskStats},
};

pub fn esc(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn attr(value: &str) -> String {
    esc(value)
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_speed(bytes_per_second: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_second))
}

pub fn format_time(value: &chrono::DateTime<chrono::Local>) -> String {
    value.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn format_opt_time(value: Option<chrono::DateTime<chrono::Local>>) -> String {
    value
        .map(|time| format_time(&time))
        .unwrap_or_else(|| "—".to_string())
}

pub fn quality_options(selected: Quality) -> String {
    Quality::all()
        .into_iter()
        .map(|quality| {
            format!(
                r#"<option value="{}"{}>{}</option>"#,
                quality.key(),
                if quality == selected { " selected" } else { "" },
                quality.label()
            )
        })
        .collect()
}

pub fn platform_options(selected: MusicPlatform) -> String {
    [
        MusicPlatform::Netease,
        MusicPlatform::QQMusic,
        MusicPlatform::Lx,
    ]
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

pub fn status_badge(status: &DownloadStatus) -> String {
    let class = match status {
        DownloadStatus::Completed { .. } => "ok",
        DownloadStatus::Failed { .. } => "bad",
        DownloadStatus::Downloading { .. }
        | DownloadStatus::Resolving
        | DownloadStatus::WritingTag => "busy",
        DownloadStatus::Skipped => "muted",
        DownloadStatus::Cancelled | DownloadStatus::Paused => "warn",
        DownloadStatus::Pending => "idle",
    };
    format!(
        r#"<span class="badge {}">{}</span>"#,
        class,
        esc(status.label())
    )
}

pub fn progress_bar(status: &DownloadStatus) -> String {
    let percent = status.progress_percent().clamp(0.0, 100.0);
    let detail = match status {
        DownloadStatus::Pending => "等待开始".to_string(),
        DownloadStatus::Resolving => "解析音源中".to_string(),
        DownloadStatus::Downloading {
            speed_bps,
            downloaded,
            ..
        } => format!(
            "{percent:.0}% · {} · {}",
            format_speed(*speed_bps),
            format_bytes(*downloaded)
        ),
        DownloadStatus::WritingTag => "写入标签中".to_string(),
        DownloadStatus::Paused => "已暂停，可继续".to_string(),
        DownloadStatus::Completed { size, .. } => format!("100% · {}", format_bytes(*size)),
        DownloadStatus::Failed { .. } => "下载失败".to_string(),
        DownloadStatus::Skipped => "已跳过".to_string(),
        DownloadStatus::Cancelled => "已取消".to_string(),
    };
    format!(
        r#"<div class="progress"><div class="progress-track"><div class="progress-fill" style="width:{percent:.1}%"></div></div><span class="progress-text">{}</span></div>"#,
        esc(&detail)
    )
}

pub fn flash(message: Option<&str>, error: Option<&str>) -> String {
    let mut html = String::new();
    if let Some(message) = message.filter(|value| !value.trim().is_empty()) {
        html.push_str(&format!(
            r#"<div class="alert success">{}</div>"#,
            esc(message)
        ));
    }
    if let Some(error) = error.filter(|value| !value.trim().is_empty()) {
        html.push_str(&format!(r#"<div class="alert error">{}</div>"#, esc(error)));
    }
    html
}

/// A fixed notification on the right side of the viewport.  Long-running
/// integrations use this instead of a page-top alert so the message stays
/// next to the action that produced it.
pub fn side_notice(success: Option<&str>, error: Option<&str>) -> String {
    let (kind, dot, title, body) =
        if let Some(error) = error.filter(|value| !value.trim().is_empty()) {
            ("error", "bad", "飞牛音乐操作失败", error)
        } else if let Some(message) = success.filter(|value| !value.trim().is_empty()) {
            ("success", "ok", "飞牛音乐", message)
        } else {
            return String::new();
        };
    format!(
        r#"<div class="side-notice {kind}" role="alert" aria-live="assertive">
  <div class="side-notice-head"><span class="dot {dot}"></span><strong>{title}</strong><button type="button" class="side-notice-close" aria-label="关闭提示" onclick="this.closest('.side-notice').remove()">×</button></div>
  <p>{body}</p>
</div>"#,
        kind = kind,
        dot = dot,
        title = esc(title),
        body = esc(body)
    )
}

pub fn empty_state(title: &str, hint: &str) -> String {
    format!(
        r#"<div class="empty"><div class="empty-icon">♪</div><p class="empty-title">{}</p><p class="empty-hint">{}</p></div>"#,
        esc(title),
        esc(hint)
    )
}

fn nav_icon(name: &str) -> String {
    let paths = match name {
        "home" => {
            r#"<path d="m3 9 9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M9 22V12h6v10"/>"#
        }
        "search" => r#"<circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/>"#,
        "download" => {
            r#"<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/><path d="M12 15V3"/>"#
        }
        "calendar" => {
            r#"<path d="M8 2v4"/><path d="M16 2v4"/><rect width="18" height="18" x="3" y="4" rx="3"/><path d="M3 10h18"/><path d="M12 14v4"/><path d="M10 16h4"/>"#
        }
        "music" => {
            r#"<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>"#
        }
        "playlist" => {
            r#"<path d="M4 6h11"/><path d="M4 12h11"/><path d="M4 18h7"/><path d="M18 9v8"/><circle cx="18" cy="19" r="2"/>"#
        }
        "user" => {
            r#"<path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2"/><circle cx="12" cy="7" r="4"/>"#
        }
        _ => {
            r#"<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.6 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.6a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/>"#
        }
    };
    format!(
        r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{paths}</svg>"#
    )
}

const THEME_INIT: &str = r#"
try {
  var savedTheme = localStorage.getItem('flux-theme');
  if (savedTheme === 'dark' || savedTheme === 'light') {
    document.documentElement.dataset.theme = savedTheme;
  }
} catch (e) {}
"#;

const APP_SCRIPT: &str = r#"
(function () {
  var root = document.documentElement;
  function setTheme(theme) {
    root.dataset.theme = theme;
    try { localStorage.setItem('flux-theme', theme); } catch (e) {}
    var button = document.getElementById('theme-toggle');
    if (button) {
      button.setAttribute('aria-label', theme === 'dark' ? '切换到浅色模式' : '切换到深色模式');
    }
  }
  window.toggleTheme = function () {
    setTheme(root.dataset.theme === 'dark' ? 'light' : 'dark');
  };
  var initialTheme = root.dataset.theme === 'dark' ? 'dark' : 'light';
  var initialButton = document.getElementById('theme-toggle');
  if (initialButton) {
    initialButton.setAttribute('aria-label', initialTheme === 'dark' ? '切换到浅色模式' : '切换到深色模式');
  }
  window.toggleNav = function (open) {
    document.body.classList.toggle('nav-open', !!open);
  };
  window.loadCsvFile = function (input, targetId, nameId) {
    var file = input.files && input.files[0];
    var target = document.getElementById(targetId);
    if (!file || !target) return;
    if (file.size > 2 * 1024 * 1024) {
      alert('CSV 不能超过 2 MB');
      input.value = '';
      return;
    }
    var filenameInput = document.getElementById('csv-filename');
    if (filenameInput) filenameInput.value = file.name || '';
    if (nameId) {
      var nameInput = document.getElementById(nameId);
      if (nameInput) nameInput.value = String(file.name || '').replace(/\.csv$/i, '').trim();
    }
    var reader = new FileReader();
    reader.onload = function () { target.value = String(reader.result || ''); };
    reader.readAsText(file);
  };
  function sourceEscape(value) {
    var holder = document.createElement('div');
    holder.textContent = String(value == null ? '' : value);
    return holder.innerHTML;
  }
  window.loadSourceFile = function (input) {
    var file = input.files && input.files[0];
    var target = document.getElementById('source-script');
    var nameInput = document.getElementById('source-file-name');
    var idInput = document.getElementById('source-id');
    if (!file || !target) return;
    if (file.size > 2 * 1024 * 1024) {
      alert('音源脚本不能超过 2 MB');
      input.value = '';
      return;
    }
    var reader = new FileReader();
    reader.onload = function () {
      target.value = String(reader.result || '');
      if (nameInput) nameInput.value = file.name;
      if (idInput) idInput.value = '';
      window.previewSourceScript();
    };
    reader.onerror = function () { alert('读取音源文件失败'); };
    reader.readAsText(file);
  };
  var sourcePreviewTimer = null;
  window.scheduleSourcePreview = function () {
    clearTimeout(sourcePreviewTimer);
    sourcePreviewTimer = setTimeout(window.previewSourceScript, 900);
  };
  window.previewSourceScript = function () {
    var scriptInput = document.getElementById('source-script');
    var preview = document.getElementById('source-preview');
    if (!scriptInput || !preview) return;
    var script = scriptInput.value || '';
    if (!script.trim()) {
      preview.innerHTML = '<span class="muted small">脚本为空，暂无可解析信息。</span>';
      return;
    }
    preview.innerHTML = '<span class="muted small">正在解析脚本信息…</span>';
    var nameInput = document.getElementById('source-file-name');
    var body = new URLSearchParams();
    body.set('script', script);
    body.set('file_name', nameInput ? nameInput.value : '');
    fetch('/sources/preview', {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8' },
      body: body.toString()
    }).then(function (response) {
      return response.json();
    }).then(function (data) {
      if (!data || !data.ok) {
        preview.innerHTML = '<span class="badge bad">解析失败</span> <span class="small">' + sourceEscape(data && data.error ? data.error : '无法解析该脚本') + '</span>';
        return;
      }
      var idInput = document.getElementById('source-id');
      if (idInput && !idInput.value.trim()) idInput.value = data.id || '';
      var qualities = (data.qualities || []).map(function (item) {
        return '<span class="badge ok">' + sourceEscape(item) + '</span>';
      }).join(' ') || '<span class="badge muted">未检测到</span>';
      var description = data.description ? '<dt>描述</dt><dd>' + sourceEscape(data.description) + '</dd>' : '';
      preview.innerHTML = '<div class="source-preview-head"><strong>已识别脚本</strong><span class="badge ok">可导入</span></div>' +
        '<dl class="kv compact">' +
        '<dt>名称</dt><dd>' + sourceEscape(data.name || data.id) + '</dd>' +
        '<dt>版本</dt><dd class="mono">' + sourceEscape(data.version || '0.0.0') + '</dd>' +
        '<dt>作者</dt><dd>' + sourceEscape(data.author || '未知作者') + '</dd>' +
        '<dt>音质</dt><dd>' + qualities + '</dd>' +
        '<dt>音源 ID</dt><dd class="mono">' + sourceEscape(data.id) + '</dd>' +
        '<dt>脚本规模</dt><dd class="small">' + sourceEscape(String(data.lines || 0)) + ' 行 · ' + (Number(data.bytes || 0) / 1024).toFixed(1) + ' KB</dd>' +
        description +
        '</dl>';
    }).catch(function () {
      preview.innerHTML = '<span class="badge bad">解析失败</span> <span class="small">请求未完成，请稍后重试。</span>';
    });
  };
  document.addEventListener('keydown', function (event) {
    if (event.key === 'Escape') {
      window.toggleNav(false);
      var onboarding = document.getElementById('onboarding');
      if (onboarding && onboarding.classList.contains('open')) window.closeOnboarding();
    }
  });
  document.addEventListener('click', function (event) {
    if (event.target.closest && event.target.closest('.sidebar a')) window.toggleNav(false);
  });

  window.toggleTrackSelection = function (checked) {
    document.querySelectorAll('.track-check').forEach(function (box) { box.checked = !!checked; });
    window.updateSelectedCount();
  };
  window.updateSelectedCount = function () {
    var count = document.querySelectorAll('.track-check:checked').length;
    var label = document.getElementById('selected-track-count');
    if (label) label.textContent = String(count);
    var master = document.getElementById('track-select-all');
    var all = document.querySelectorAll('.track-check');
    if (master) {
      master.checked = all.length > 0 && count === all.length;
      master.indeterminate = count > 0 && count < all.length;
    }
  };
  window.downloadSelectedTracks = function () {
    var indices = Array.prototype.map.call(
      document.querySelectorAll('.track-check:checked'),
      function (box) { return box.value; }
    );
    if (!indices.length) { alert('请先勾选要下载的歌曲'); return; }
    var field = document.getElementById('selected-indices');
    var form = document.getElementById('download-selected-form');
    if (!field || !form) return;
    field.value = indices.join(',');
    if (window.fluxSubmit) window.fluxSubmit(form); else form.submit();
  };
  window.downloadSingleTrack = function (index) {
    var field = document.getElementById('selected-indices');
    var form = document.getElementById('download-selected-form');
    if (!field || !form) return;
    field.value = String(index);
    if (window.fluxSubmit) window.fluxSubmit(form); else form.submit();
  };
  window.buildMatrixTargets = function () {
    var values = Array.prototype.map.call(
      document.querySelectorAll('.matrix-target:checked'),
      function (box) { return box.value; }
    );
    var platform = document.getElementById('matrix-custom-platform');
    var keyword = document.getElementById('matrix-custom-keyword');
    if (platform && keyword && keyword.value.trim()) {
      values.push(platform.value + '|' + keyword.value.trim());
    }
    if (!values.length) { alert('请至少选择一个测试目标歌曲'); return false; }
    var field = document.getElementById('matrix-targets');
    if (field) field.value = values.join('\n');
    return true;
  };

  var ONBOARDING_KEY = 'flux:onboarding:v1';
  var onboardingSteps = [
    {
      title: '先确认音乐库位置',
      copy: '打开系统设置，确认音乐库目录和下载缓存目录。之后的下载、扫描和歌单都会以这里为基准。',
      href: '/settings',
      action: '去确认目录'
    },
    {
      title: '同步音源，一次跑完',
      copy: '在音源管理点“同步 pdone 仓库”。新版会按设置的并发数并行下载并健康检查，不必再等所有音源逐个跑完。',
      href: '/sources',
      action: '去同步音源'
    },
    {
      title: '登录账号或导入歌单',
      copy: '登录网易云、QQ 音乐账号可解锁 VIP 音质；也可以直接导入 CSV 歌单或分享链接，没有账号也能先用手上的歌单。',
      href: '/accounts',
      action: '去登录账号'
    },
    {
      title: '搜索、下载、自动任务',
      copy: '顶部搜索框支持全源搜索；勾选歌曲即可下载，左侧还能配置定时任务、查看下载队列。需要时从侧栏“使用指引”重新打开本向导。',
      href: '/search',
      action: '开始使用'
    }
  ];
  var onboardingIndex = 0;

  function onboardingSeen() {
    try { return localStorage.getItem(ONBOARDING_KEY) === '1'; } catch (e) { return false; }
  }

  function renderOnboarding() {
    var step = onboardingSteps[onboardingIndex] || onboardingSteps[0];
    var panel = document.getElementById('onboarding');
    if (!panel) return;
    var kicker = document.getElementById('onboarding-kicker');
    var title = document.getElementById('onboarding-title');
    var copy = document.getElementById('onboarding-copy');
    var dots = document.getElementById('onboarding-dots');
    var go = document.getElementById('onboarding-go');
    var next = document.getElementById('onboarding-next');
    if (kicker) kicker.textContent = '快速开始 · ' + (onboardingIndex + 1) + '/' + onboardingSteps.length;
    if (title) title.textContent = step.title;
    if (copy) copy.textContent = step.copy;
    if (dots) {
      dots.innerHTML = onboardingSteps.map(function (_, index) {
        return '<span class="onboarding-dot' + (index === onboardingIndex ? ' active' : '') + '"></span>';
      }).join('');
    }
    if (go) {
      go.href = step.href;
      go.textContent = step.action;
    }
    if (next) {
      next.textContent = onboardingIndex === onboardingSteps.length - 1 ? '完成' : '下一步';
    }
  }

  window.openOnboarding = function (force) {
    if (!force && onboardingSeen()) return;
    var panel = document.getElementById('onboarding');
    if (!panel) return;
    onboardingIndex = 0;
    renderOnboarding();
    panel.classList.add('open');
    panel.setAttribute('aria-hidden', 'false');
    document.body.classList.add('onboarding-open');
  };

  window.closeOnboarding = function () {
    var panel = document.getElementById('onboarding');
    if (panel) {
      panel.classList.remove('open');
      panel.setAttribute('aria-hidden', 'true');
    }
    document.body.classList.remove('onboarding-open');
    try { localStorage.setItem(ONBOARDING_KEY, '1'); } catch (e) {}
  };

  window.onboardingNext = function () {
    if (onboardingIndex >= onboardingSteps.length - 1) {
      window.closeOnboarding();
      return;
    }
    onboardingIndex += 1;
    renderOnboarding();
  };

  function maybeOpenOnboarding() {
    // 首次使用引导只在首页出现；设置页、搜索页等内部页面必须先能点击。
    if (location.pathname !== '/' && location.pathname !== '') return;
    if (!onboardingSeen()) window.openOnboarding(false);
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', maybeOpenOnboarding);
  } else {
    setTimeout(maybeOpenOnboarding, 0);
  }
})();
"#;

// 全站点击反馈：表单提交 / HTMX 请求 / 点击触发的 fetch 都会给按钮加上
// 转圈并阻止重复点击，同时用顶部进度条提示页面正在切换。
const LOADING_SCRIPT: &str = r#"
(function () {
  if (window.__fluxLoading) return;
  window.__fluxLoading = true;
  var root = document.documentElement;

  var bar = document.createElement('div');
  bar.className = 'route-progress';
  bar.setAttribute('aria-hidden', 'true');
  function mountBar() {
    if (bar.parentNode || !document.body) return;
    document.body.appendChild(bar);
  }
  mountBar();
  document.addEventListener('DOMContentLoaded', mountBar);

  var routeTimer = null;
  function routeStart() {
    root.classList.add('pjax-loading');
    clearTimeout(routeTimer);
    routeTimer = setTimeout(routeEnd, 10000);
  }
  function routeEnd() {
    clearTimeout(routeTimer);
    root.classList.remove('pjax-loading');
  }
  window.addEventListener('pageshow', routeEnd);

  var busy = new WeakMap();
  function clearBusy(el) {
    if (!el) return;
    var record = busy.get(el);
    if (record) {
      clearTimeout(record.timer);
      busy.delete(el);
    }
    if (el.classList) el.classList.remove('is-busy');
    el.removeAttribute('aria-busy');
    el.removeAttribute('aria-disabled');
    if (el.tagName === 'BUTTON' && el.dataset.fluxPrevDisabled !== '1') el.disabled = false;
    if (el.dataset) delete el.dataset.fluxPrevDisabled;
  }
  function markBusy(el, options) {
    options = options || {};
    if (!el || el.nodeType !== 1 || el.hasAttribute('data-no-busy')) return null;
    var isButton = el.tagName === 'BUTTON';
    if (!isButton && !(el.classList && el.classList.contains('btn'))) return null;
    if (el.classList && el.classList.contains('is-busy')) return el;
    if (el.classList) el.classList.add('is-busy');
    el.setAttribute('aria-busy', 'true');
    if (isButton && options.disable !== false) {
      el.dataset.fluxPrevDisabled = el.disabled ? '1' : '0';
      el.disabled = true;
    }
    var record = { since: Date.now(), timer: 0 };
    record.timer = setTimeout(function () { clearBusy(el); }, options.timeout || 30000);
    busy.set(el, record);
    return el;
  }
  // 请求往往几十毫秒就返回，短暂延迟可以避免转圈只闪一下。
  function release(el, minMillis) {
    if (!el) return;
    var record = busy.get(el);
    var elapsed = record ? Date.now() - record.since : 100000;
    var wait = Math.max(0, (minMillis || 0) - elapsed);
    setTimeout(function () { clearBusy(el); }, wait);
  }
  window.fluxBusy = { mark: markBusy, clear: clearBusy, release: release, route: routeStart };

  // 记录本次点击的按钮，供同步发起的 fetch 关联转圈状态。
  var pendingClick = null;
  document.addEventListener('click', function (event) {
    var el = event.target.closest ? event.target.closest('button, .btn') : null;
    if (el && el.closest && el.closest('#audio-player')) el = null;
    pendingClick = el;
    setTimeout(function () { pendingClick = null; }, 0);
  }, true);

  if (window.fetch) {
    var nativeFetch = window.fetch;
    window.fetch = function () {
      var el = pendingClick;
      pendingClick = null;
      var marked = el ? markBusy(el, { timeout: 30000 }) : null;
      var result = nativeFetch.apply(this, arguments);
      if (marked) {
        result.then(function () { release(marked, 320); },
          function () { release(marked, 320); });
      }
      return result;
    };
  }

  // 普通表单提交（整页跳转）：按钮立即进入加载态，并避免重复提交。
  document.addEventListener('submit', function (event) {
    if (event.defaultPrevented) return;
    var form = event.target;
    if (!form || form.tagName !== 'FORM') return;
    if (form.hasAttribute('hx-post') || form.hasAttribute('hx-put') ||
        form.hasAttribute('hx-delete') || form.hasAttribute('hx-patch')) return;
    var target = (form.getAttribute('target') || '').toLowerCase();
    if (target && target !== '_self') return;
    if (form.dataset.fluxSubmitting === '1') {
      event.preventDefault();
      return;
    }
    form.dataset.fluxSubmitting = '1';
    // 页面若因下载等原因没有跳转，允许稍后重新提交。
    setTimeout(function () {
      if (document.body.contains(form)) form.dataset.fluxSubmitting = '0';
    }, 30000);
    var button = event.submitter;
    if (!button || button.type !== 'submit') {
      button = form.querySelector('button[type=submit], input[type=submit]');
    }
    markBusy(button, { disable: false, timeout: 30000 });
    routeStart();
  }, false);

  // 代码里直接 form.submit() 不会触发 submit 事件，改用这个入口。
  window.fluxSubmit = function (form) {
    if (!form) return;
    var button = pendingClick || form.querySelector('button[type=submit]');
    markBusy(button, { disable: false, timeout: 30000 });
    routeStart();
    form.submit();
  };

  // <select onchange="this.form.submit()"> 这类隐式提交也给顶部反馈。
  document.addEventListener('change', function (event) {
    var el = event.target;
    var handler = el && el.getAttribute ? (el.getAttribute('onchange') || '') : '';
    if (handler.indexOf('.submit(') !== -1) routeStart();
  }, true);

  // HTMX 请求：只对写操作加转圈，轮询用的 GET 保持静默。
  var htmxBusy = new WeakMap();
  document.addEventListener('htmx:beforeRequest', function (event) {
    var detail = event.detail || {};
    var elt = detail.elt;
    if (!elt || !elt.tagName) return;
    var verb = String((detail.requestConfig && detail.requestConfig.verb) || '').toLowerCase();
    if (!verb) {
      var owner = elt.closest ? (elt.closest('[hx-post],[hx-put],[hx-patch],[hx-delete],[hx-get]') || elt) : elt;
      var attrs = ['hx-post', 'hx-put', 'hx-patch', 'hx-delete', 'hx-get'];
      for (var i = 0; i < attrs.length; i++) {
        if (owner.hasAttribute && owner.hasAttribute(attrs[i])) { verb = attrs[i].slice(3); break; }
      }
    }
    if (!verb || verb === 'get') return;
    var target = elt.tagName === 'FORM' ? (elt.querySelector('button[type=submit]') || elt) : elt;
    var marked = markBusy(target, { disable: false, timeout: 60000 });
    if (marked) htmxBusy.set(elt, marked);
  });
  function htmxDone(event) {
    var elt = event.detail && event.detail.elt;
    if (!elt) return;
    var marked = htmxBusy.get(elt);
    if (!marked) return;
    htmxBusy.delete(elt);
    release(marked, 280);
  }
  ['htmx:afterRequest', 'htmx:responseError', 'htmx:sendError', 'htmx:abort'].forEach(function (name) {
    document.addEventListener(name, htmxDone);
  });
})();
"#;

const PLAYER_SCRIPT: &str = r#"
(function () {
  var audio = document.getElementById('audio-player-audio');
  if (!audio) return;
  var player = document.getElementById('audio-player');
  var cover = document.getElementById('player-cover');
  var title = document.getElementById('player-title');
  var artist = document.getElementById('player-artist');
  var toggle = document.getElementById('player-toggle');
  var seek = document.getElementById('player-seek');
  var current = document.getElementById('player-current');
  var duration = document.getElementById('player-duration');
  var volume = document.getElementById('player-volume');
  var queue = [];
  var currentIndex = -1;
  var loadToken = 0;
  var prefetchKey = '';
  var seeking = false;
  var failureStreak = 0;

  function fmt(value) {
    if (!isFinite(value) || value < 0) value = 0;
    var total = Math.floor(value);
    var minutes = Math.floor(total / 60);
    var seconds = total % 60;
    return minutes + ':' + (seconds < 10 ? '0' : '') + seconds;
  }

  function setPlaying(playing) {
    toggle.textContent = playing ? '⏸' : '▶';
    toggle.setAttribute('aria-label', playing ? '暂停' : '播放');
  }

  function setCover(url) {
    if (url) {
      cover.style.backgroundImage = 'url("' + url.replace(/"/g, '\\"') + '")';
      cover.textContent = '';
      cover.classList.add('has-image');
    } else {
      cover.style.backgroundImage = '';
      cover.textContent = '♪';
      cover.classList.remove('has-image');
    }
  }

  function show(item, response) {
    player.hidden = false;
    document.body.classList.add('player-open');
    title.textContent = response.title || item.title || '未知歌曲';
    artist.textContent = (response.artist || item.artist || '未知艺术家') + (response.quality_label ? ' · ' + response.quality_label : '');
    setCover(response.cover_url || item.cover);
    duration.textContent = fmt(response.duration_secs || item.duration);
  }

  function prefetchNext(index, token) {
    var tracks = [];
    for (var i = index + 1; i < queue.length && tracks.length < 3; i++) {
      if (queue[i] && queue[i].track) tracks.push(queue[i].track);
    }
    if (!tracks.length) return;
    var key = token + ':' + index;
    if (prefetchKey === key) return;
    prefetchKey = key;
    fetch('/api/playback/prefetch', {
      method: 'POST',
      headers: {'Content-Type': 'application/json', 'Accept': 'application/json'},
      body: JSON.stringify({
        current: queue[index] && queue[index].track,
        tracks: tracks,
        quality: 'lossless'
      })
    }).catch(function () {});
  }

  function collect(table) {
    return Array.prototype.map.call(table.querySelectorAll('.track-play'), function (button) {
      var row = button.closest('tr');
      var rawTrack = row ? row.getAttribute('data-track') : '';
      var track = null;
      if (rawTrack) { try { track = JSON.parse(rawTrack); } catch (error) { track = null; } }
      return {
        playlistId: table.getAttribute('data-playlist-id'),
        index: Number(button.getAttribute('data-index')),
        track: track,
        title: row ? (row.getAttribute('data-title') || '') : '',
        artist: row ? (row.getAttribute('data-artist') || '') : '',
        cover: row ? (row.getAttribute('data-cover') || '') : '',
        localGuid: row ? (row.getAttribute('data-local-guid') || '') : '',
        duration: row ? Number(row.getAttribute('data-duration') || 0) : 0
      };
    });
  }

  async function playAt(index, autoSkip) {
    if (index < 0 || index >= queue.length) return;
    var item = queue[index];
    currentIndex = index;
    var token = ++loadToken;
    player.hidden = false;
    document.body.classList.add('player-open');
    title.textContent = item.title || '正在解析…';
    artist.textContent = (item.artist || '') + ' · 正在获取播放地址';
    setCover(item.cover);
    player.classList.add('loading');
    try {
      var body = item.track
        ? {track: item.track}
        : {playlist_id: item.playlistId, index: item.index};
      if (item.localGuid) body.local_guid = item.localGuid;
      var response = await fetch('/api/playback', {
        method: 'POST',
        headers: {'Content-Type': 'application/json', 'Accept': 'application/json'},
        body: JSON.stringify(body)
      });
      var data = await response.json();
      if (token !== loadToken) return;
      if (!response.ok || data.error) throw new Error(data.error || '无法获取播放地址');
      failureStreak = 0;
      show(item, data);
      audio.src = data.stream_url;
      audio.load();
      prefetchNext(index, token);
      try {
        await audio.play();
        setPlaying(true);
      } catch (playError) {
        if (token !== loadToken) return;
        setPlaying(false);
        artist.textContent = (data.artist || item.artist || '') + ' · 点击播放';
      }
    } catch (error) {
      if (token !== loadToken) return;
      var message = error && error.message ? error.message : '播放失败';
      setPlaying(false);
      if (autoSkip && currentIndex + 1 < queue.length) {
        failureStreak++;
        if (failureStreak <= 5) {
          artist.textContent = (item.title || '当前歌曲') + '：' + message + '，正在尝试下一首…';
          setTimeout(function () {
            if (token === loadToken) playAt(currentIndex + 1, true);
          }, 400);
        } else {
          artist.textContent = '连续多首无法播放，请检查音源或账号后再试';
        }
      } else {
        artist.textContent = (item.title ? item.title + '：' : '') + message;
      }
    } finally {
      if (token === loadToken) player.classList.remove('loading');
    }
  }

  function playTable(table, start) {
    if (!table) return;
    queue = collect(table);
    failureStreak = 0;
    playAt(start || 0, true);
  }

  document.addEventListener('click', function (event) {
    var button = event.target.closest && event.target.closest('.track-play');
    if (button) {
      event.preventDefault();
      var table = button.closest('[data-playlist-id]');
      if (table) {
        queue = collect(table);
        failureStreak = 0;
        var index = queue.findIndex(function (item) { return item.index === Number(button.getAttribute('data-index')); });
        playAt(index >= 0 ? index : 0, false);
        return;
      }
    }
    var playAll = event.target.closest && event.target.closest('[data-play-all]');
    if (playAll) {
      event.preventDefault();
      var target = document.querySelector('[data-playlist-id="' + playAll.getAttribute('data-play-all') + '"]');
      playTable(target, 0);
      return;
    }
    var direct = event.target.closest && event.target.closest('[data-track-json]');
    if (direct) {
      event.preventDefault();
      var raw = direct.getAttribute('data-track-json');
      if (!raw) return;
      var track = null;
      try { track = JSON.parse(raw); } catch (error) { return; }
      queue = [{
        track: track,
        title: track.title || '',
        artist: track.artist || '',
        cover: track.cover_url || '',
        duration: track.duration_secs || 0
      }];
      failureStreak = 0;
      playAt(0, false);
    }
  });

  toggle.addEventListener('click', function () {
    if (audio.paused) audio.play().then(function () { setPlaying(true); }).catch(function () {});
    else { audio.pause(); setPlaying(false); }
  });
  document.getElementById('player-prev').addEventListener('click', function () { if (currentIndex > 0) playAt(currentIndex - 1, false); });
  document.getElementById('player-next').addEventListener('click', function () { if (currentIndex + 1 < queue.length) playAt(currentIndex + 1, true); });
  audio.addEventListener('play', function () { setPlaying(true); });
  audio.addEventListener('pause', function () { setPlaying(false); });
  audio.addEventListener('ended', function () { if (currentIndex + 1 < queue.length) playAt(currentIndex + 1, true); });
  audio.addEventListener('loadedmetadata', function () {
    duration.textContent = fmt(audio.duration);
    seek.max = '1000';
  });
  audio.addEventListener('timeupdate', function () {
    if (!seeking && isFinite(audio.duration) && audio.duration > 0) {
      seek.value = String(Math.round(audio.currentTime / audio.duration * 1000));
      current.textContent = fmt(audio.currentTime);
    }
  });
  seek.addEventListener('input', function () {
    seeking = true;
    current.textContent = fmt(Number(seek.value) / 1000 * (audio.duration || 0));
  });
  seek.addEventListener('change', function () {
    if (isFinite(audio.duration) && audio.duration > 0) {
      audio.currentTime = Number(seek.value) / 1000 * audio.duration;
    }
    seeking = false;
  });
  volume.addEventListener('input', function () {
    audio.volume = Number(volume.value) / 100;
    try { localStorage.setItem('flux-volume', volume.value); } catch (e) {}
  });
  try {
    var savedVolume = localStorage.getItem('flux-volume');
    if (savedVolume !== null) { volume.value = savedVolume; audio.volume = Number(savedVolume) / 100; }
    else { audio.volume = 0.8; }
  } catch (e) { audio.volume = 0.8; }
  document.getElementById('player-close').addEventListener('click', function () {
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
    player.hidden = true;
    document.body.classList.remove('player-open');
  });
})();
"#;

const PJAX_SCRIPT: &str = r#"
(function () {
  if (window.__fluxPjax) return;
  window.__fluxPjax = true;
  var current = document.querySelector('.main .content');
  if (!current) return;
  var navSeq = 0;

  function markNav(url) {
    var path = new URL(url, location.href).pathname;
    document.querySelectorAll('.nav-item').forEach(function (link) {
      var href = link.getAttribute('href') || '';
      link.classList.toggle('active', href === path || (href !== '/' && path.indexOf(href) === 0));
    });
  }

  function swap(html, url, push) {
    var doc = new DOMParser().parseFromString(html, 'text/html');
    var next = doc.querySelector('.main .content');
    if (!next) { location.href = url; return; }
    current.innerHTML = next.innerHTML;
    // PJAX replaces the content with innerHTML, so HTMX never sees the new
    // nodes. Without this, hx-get polling (notably the download task list)
    // stays frozen on the first snapshot.
    if (window.htmx && window.htmx.process) window.htmx.process(current);
    var nextTop = doc.querySelector('.topbar .right');
    var top = document.querySelector('.topbar .right');
    if (nextTop && top) top.innerHTML = nextTop.innerHTML;
    if (doc.title) document.title = doc.title;
    markNav(url);
    if (push) history.pushState({ fluxPjax: true }, '', url);
    window.scrollTo(0, 0);
    current.dispatchEvent(new CustomEvent('flux:pjax', {bubbles: true}));
  }

  async function navigate(url, push) {
    navSeq += 1;
    var seq = navSeq;
    var startedAt = Date.now();
    document.documentElement.classList.add('pjax-loading');
    try {
      var response = await fetch(url, {
        headers: {'X-Requested-With': 'pjax', 'Accept': 'text/html'},
        credentials: 'same-origin',
        cache: 'no-store'
      });
      if (!response.ok) throw new Error('HTTP ' + response.status);
      var html = await response.text();
      swap(html, url, push);
    } catch (error) {
      location.href = url;
    } finally {
      // 本地响应常常几十毫秒就返回，进度条至少停留一小会儿，避免只闪一下。
      var wait = Math.max(0, 420 - (Date.now() - startedAt));
      setTimeout(function () {
        if (seq === navSeq) document.documentElement.classList.remove('pjax-loading');
      }, wait);
    }
  }

  document.addEventListener('click', function (event) {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    var link = event.target.closest && event.target.closest('a[href]');
    if (!link || link.target && link.target !== '_self' || link.hasAttribute('download')) return;
    if (link.closest('[data-no-pjax]')) return;
    var raw = link.getAttribute('href');
    if (!raw || raw.charAt(0) === '#' || /^(mailto|tel|javascript):/i.test(raw)) return;
    var url = new URL(link.href, location.href);
    if (url.origin !== location.origin) return;
    if (url.pathname.indexOf('/api/') === 0) return;
    event.preventDefault();
    navigate(url.pathname + url.search, true);
  });

  window.addEventListener('popstate', function () {
    navigate(location.pathname + location.search, false);
  });

  // In-page refresh used after background jobs finish. A full location.reload
  // would destroy the <audio> element and interrupt playback.
  window.fluxPjaxReload = function () {
    navigate(location.pathname + location.search, false);
  };
})();
"#;

const PROGRESS_SCRIPT: &str = r#"
(function () {
  var panel = document.getElementById('sync-progress');
  if (!panel) return;
  var reloaded = false;
  var lastJobs = [];
  var dismissed = {};
  try { dismissed = JSON.parse(sessionStorage.getItem('flux-dismissed-jobs') || '{}') || {}; } catch (error) { dismissed = {}; }
  function saveDismissed() {
    var cutoff = Date.now() - 60 * 60 * 1000;
    Object.keys(dismissed).forEach(function (key) {
      if (!dismissed[key] || dismissed[key] < cutoff) delete dismissed[key];
    });
    try { sessionStorage.setItem('flux-dismissed-jobs', JSON.stringify(dismissed)); } catch (error) {}
  }
  function esc(value) {
    return String(value == null ? '' : value).replace(/[&<>"']/g, function (ch) {
      return {'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[ch];
    });
  }
  function status(job) {
    if (job.status === 'running') return '<span class="dot busy"></span>';
    if (job.status === 'failed') return '<span class="dot bad"></span>';
    return '<span class="dot ok"></span>';
  }
  function shouldHide(job) {
    if (dismissed[job.id]) return true;
    if (job.status !== 'failed' && job.status !== 'completed') return false;
    if (!job.finished_at) return false;
    var age = Date.now() - Date.parse(job.finished_at);
    if (!isFinite(age)) return false;
    // Failures used to sit on the right forever when a slow refresh kept the
    // job alive. Hide them quickly; the close button remains for immediate use.
    return age > (job.status === 'failed' ? 8000 : 5000);
  }
  function render(jobs) {
    lastJobs = jobs;
    var visible = jobs.filter(function (job) { return !shouldHide(job); });
    panel.hidden = !visible.length;
    panel.innerHTML = visible.map(function (job) {
      return '<div class="sync-job ' + esc(job.status) + '" data-job-id="' + esc(job.id) + '">' +
        '<div class="sync-job-head">' + status(job) + '<strong>' + esc(job.title) + '</strong>' +
        '<span class="sync-percent">' + Math.round(job.percent || 0) + '%</span>' +
        '<button type="button" class="sync-close" aria-label="关闭进度">×</button></div>' +
        '<div class="sync-track"><div class="sync-fill" style="width:' + Math.max(2, job.percent || 0) + '%"></div></div>' +
        '<div class="sync-detail">' + esc(job.detail) + '</div></div>';
    }).join('');
  }
  panel.addEventListener('click', function (event) {
    var button = event.target.closest && event.target.closest('.sync-close');
    if (!button) return;
    var card = button.closest('.sync-job');
    if (!card) return;
    var id = card.getAttribute('data-job-id');
    if (!id) return;
    dismissed[id] = Date.now();
    saveDismissed();
    render(lastJobs);
  });
  var taskActionBusy = false;
  window.toggleAllTaskSelection = function (checked) {
    var boxes = document.querySelectorAll('#task-table .task-select');
    for (var i = 0; i < boxes.length; i++) boxes[i].checked = !!checked;
    window.updateTaskSelection();
  };
  window.updateTaskSelection = function () {
    var boxes = document.querySelectorAll('#task-table .task-select');
    var selected = 0;
    for (var i = 0; i < boxes.length; i++) if (boxes[i].checked) selected++;
    var all = document.getElementById('task-select-all');
    if (all) {
      all.checked = boxes.length > 0 && selected === boxes.length;
      all.indeterminate = selected > 0 && selected < boxes.length;
    }
    var count = document.getElementById('task-selected-count');
    if (count) count.textContent = '已选 ' + selected + ' 项';
    var button = document.querySelector('button[form="task-delete-form"]');
    if (button) button.disabled = selected === 0;
  };
  document.addEventListener('change', function (event) {
    var target = event.target;
    if (target && (target.classList.contains('task-select') || target.id === 'task-select-all')) {
      window.updateTaskSelection();
    }
  });
  document.addEventListener('submit', function (event) {
    if (event.defaultPrevented) return;
    var form = event.target.closest && event.target.closest('form[data-task-action]');
    if (!form) return;
    taskActionBusy = true;
    var button = form.querySelector('button');
    if (button) {
      button.disabled = true;
      button.textContent = '处理中…';
    }
  });
  window.addEventListener('pageshow', function () { taskActionBusy = false; });
  window.updateTaskSelection();
  var taskRefreshBusy = false;
  async function tickTaskTable() {
    if (taskActionBusy || taskRefreshBusy || document.hidden) {
      setTimeout(tickTaskTable, 10000);
      return;
    }
    var table = document.getElementById('task-table');
    if (!table) {
      setTimeout(tickTaskTable, 10000);
      return;
    }
    var url = table.getAttribute('data-task-refresh');
    if (!url) {
      setTimeout(tickTaskTable, 10000);
      return;
    }
    taskRefreshBusy = true;
    try {
      var response = await fetch(url, {
        headers: {'X-Requested-With': 'task-refresh', 'Accept': 'text/html'},
        credentials: 'same-origin',
        cache: 'no-store'
      });
      if (!response.ok) throw new Error('HTTP ' + response.status);
      var html = await response.text();
      var doc = new DOMParser().parseFromString(html, 'text/html');
      var next = doc.querySelector('#task-table');
      var current = document.getElementById('task-table');
      if (next && current && current.parentNode) {
        var host = current.parentNode;
        current.replaceWith(next);
        window.updateTaskSelection();
        if (typeof window.fluxEnhanceTables === 'function') window.fluxEnhanceTables(host);
      }
    } catch (error) {
      // Keep the last good snapshot; the next tick retries.
    } finally {
      taskRefreshBusy = false;
    }
    setTimeout(tickTaskTable, 10000);
  }
  tickTaskTable();

  // 窄屏下把普通数据表转成逐行卡片，避免歌名和路径被挤成竖排。
  // 矩阵表列太多，仍然保留横向滚动。
  function enhanceMobileTables(root) {
    if (!root || !root.querySelectorAll) return;
    var tables = root.querySelectorAll('table');
    Array.prototype.forEach.call(tables, function (table) {
      if (table.dataset.mobileCards === '1' || table.dataset.mobileCards === 'off') return;
      if (table.closest('.matrix-table')) {
        table.dataset.mobileCards = 'off';
        return;
      }
      var headRow = table.querySelector('thead tr:last-child');
      if (!headRow || headRow.cells.length < 2 || !table.tBodies.length) return;
      if (table.querySelector('tbody td[colspan]')) {
        table.dataset.mobileCards = 'off';
        return;
      }
      var labels = Array.prototype.map.call(headRow.cells, function (cell) {
        return (cell.textContent || '').replace(/\s+/g, ' ').trim();
      });
      var primaryLabels = ['歌曲', '歌单', '任务', '平台 / 账号', '音源', '检查项'];
      Array.prototype.forEach.call(table.tBodies, function (body) {
        Array.prototype.forEach.call(body.rows, function (row) {
          var hasCheck = false;
          Array.prototype.forEach.call(row.cells, function (cell, index) {
            var label = labels[index] || '';
            if (!label) {
              var checkbox = cell.querySelector('input[type=checkbox]');
              if (checkbox) label = '选择';
            }
            cell.setAttribute('data-label', label);
            if (cell.classList.contains('check') || cell.querySelector('input[type=checkbox]')) {
              cell.classList.add('mobile-check');
              hasCheck = true;
            }
            if (primaryLabels.indexOf(label) !== -1) cell.classList.add('cell-primary');
          });
          if (hasCheck) row.classList.add('has-check');
        });
      });
      table.classList.add('mobile-cards');
      if (table.parentElement && table.parentElement.classList.contains('table-scroll')) {
        table.parentElement.classList.add('mobile-cards-wrap');
      }
      table.dataset.mobileCards = '1';
    });
  }
  window.fluxEnhanceTables = enhanceMobileTables;
  enhanceMobileTables(document);
  document.addEventListener('flux:pjax', function (event) {
    enhanceMobileTables(event.target && event.target.querySelectorAll ? event.target : document);
  });
  document.addEventListener('htmx:afterSwap', function (event) {
    enhanceMobileTables(event.detail && event.detail.target ? event.detail.target : document);
  });
  document.addEventListener('htmx:afterSettle', function (event) {
    enhanceMobileTables(event.detail && event.detail.target ? event.detail.target : document);
  });

  async function tick() {
    try {
      var response = await fetch('/api/progress', {headers: {'Accept': 'application/json'}, cache: 'no-store'});
      var data = await response.json();
      var jobs = data.jobs || [];
      render(jobs);
      jobs.forEach(function (job) {
        var key = 'progress-reload:' + job.id;
        if (job.status === 'completed' && job.reload_on_done && !reloaded) {
          var seen = false;
          try { seen = sessionStorage.getItem(key) === '1'; } catch (error) { seen = false; }
          if (!seen) {
            reloaded = true;
            try { sessionStorage.setItem(key, '1'); } catch (error) {}
            setTimeout(function () {
              if (typeof window.fluxPjaxReload === 'function') window.fluxPjaxReload();
              else location.reload();
            }, 900);
          }
        }
      });
      setTimeout(tick, data.active ? 900 : 4000);
    } catch (error) {
      setTimeout(tick, 5000);
    }
  }
  tick();
})();
"#;

const STYLE: &str = r##"
:root {
  color-scheme: light;
  --bg:#f1f4ef;
  --surface:#fbfcfa;
  --surface-strong:#ffffff;
  --sidebar:#f7f9f5;
  --sidebar-soft:#e8eee6;
  --text:#1f2a23;
  --muted:#6b7a70;
  --line:#e0e7de;
  --line-strong:#d2ddd2;
  --brand:#416a52;
  --brand-strong:#32543f;
  --brand-soft:#e5efe7;
  --brand-ink:#f8fbf9;
  --field:#f4f7f2;
  --row-hover:#f7faf6;
  --glow:rgba(91,138,102,.16);
  --shadow:0 18px 50px rgba(35,55,42,.075);
  --shadow-soft:0 8px 24px rgba(35,55,42,.055);
  --ok:#2f7a57;
  --ok-soft:#e4f2e9;
  --bad:#b04e4a;
  --bad-soft:#f8e9e7;
  --warn:#96671f;
  --warn-soft:#f7eedb;
  --idle:#eef2ed;
  --idle-text:#6f7b73;
  --scrollbar:#c9d4ca;
}
:root[data-theme="dark"] {
  color-scheme: dark;
  --bg:#131915;
  --surface:#1a221c;
  --surface-strong:#202a23;
  --sidebar:#171e19;
  --sidebar-soft:#263129;
  --text:#ecf2ec;
  --muted:#9aa89e;
  --line:#2d3931;
  --line-strong:#3a473d;
  --brand:#9ac8a7;
  --brand-strong:#b7dcc2;
  --brand-soft:#26372c;
  --brand-ink:#162018;
  --field:#222c25;
  --row-hover:#222d26;
  --glow:rgba(92,152,110,.13);
  --shadow:0 20px 54px rgba(0,0,0,.26);
  --shadow-soft:0 8px 24px rgba(0,0,0,.18);
  --ok:#84c7a4;
  --ok-soft:#22362b;
  --bad:#e49b98;
  --bad-soft:#3a2523;
  --warn:#e0ba79;
  --warn-soft:#3a3021;
  --idle:#29332c;
  --idle-text:#a0ada3;
  --scrollbar:#445147;
}
* { box-sizing:border-box; }
html { height:100%; }
body {
  margin:0;
  min-height:100%;
  font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","Segoe UI","PingFang SC","Microsoft YaHei",sans-serif;
  background:var(--bg);
  color:var(--text);
  font-size:14px;
  line-height:1.6;
  -webkit-font-smoothing:antialiased;
  text-rendering:optimizeLegibility;
}
body.nav-open { overflow:hidden; }
::selection { background:var(--brand-soft); color:var(--brand-strong); }
::-webkit-scrollbar { width:10px; height:10px; }
::-webkit-scrollbar-track { background:transparent; }
::-webkit-scrollbar-thumb { background:var(--scrollbar); border:3px solid transparent; border-radius:99px; background-clip:padding-box; }
a { color:var(--brand); text-decoration:none; }
a:hover { color:var(--brand-strong); }
a:focus-visible, button:focus-visible, .nav-item:focus-visible { outline:2px solid var(--brand); outline-offset:2px; }
svg { display:block; }
.app-atmosphere {
  min-height:100vh;
  min-height:100dvh;
  background-color:var(--bg);
  background-image:
    radial-gradient(ellipse at 100% 100%, var(--glow), transparent 55%),
    radial-gradient(ellipse at 0% 0%, color-mix(in oklab, var(--glow) 55%, transparent), transparent 42%);
}
.layout { display:flex; gap:14px; height:100vh; height:100dvh; max-width:1720px; margin:0 auto; padding:14px; }

.sidebar {
  position:sticky;
  top:14px;
  display:flex;
  flex:0 0 224px;
  flex-direction:column;
  width:224px;
  height:calc(100vh - 28px);
  height:calc(100dvh - 28px);
  padding:14px 12px 12px;
  overflow:auto;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:22px;
  background:color-mix(in oklab, var(--sidebar) 93%, transparent);
  color:var(--text);
  backdrop-filter:blur(18px) saturate(115%);
  scrollbar-width:none;
}
.sidebar::-webkit-scrollbar { display:none; }
.logo {
  display:flex;
  align-items:center;
  gap:11px;
  padding:6px 8px 20px;
  color:var(--text);
}
.logo:hover { color:var(--text); }
.logo-mark {
  display:grid;
  flex:0 0 42px;
  width:42px;
  height:42px;
  place-items:center;
  border-radius:14px;
  background:linear-gradient(145deg,#4e7960,#2e4c3a);
  color:#f6fbf7;
  box-shadow:0 8px 18px rgba(39,71,51,.22);
}
.logo-mark svg { width:21px; height:21px; }
.logo-copy { min-width:0; }
.logo strong { display:block; font-size:16px; font-weight:700; line-height:1.2; letter-spacing:-.03em; }
.logo span { display:block; margin-top:3px; color:var(--muted); font-size:10.5px; letter-spacing:.08em; }
.nav { display:flex; flex-direction:column; gap:3px; }
.nav-label {
  margin:16px 12px 6px;
  color:var(--muted);
  font-size:10px;
  font-weight:650;
  letter-spacing:.16em;
  text-transform:uppercase;
}
.nav-item {
  position:relative;
  display:flex;
  align-items:center;
  gap:11px;
  min-height:44px;
  padding:10px 12px;
  border-radius:14px;
  color:var(--muted);
  font-size:14px;
  font-weight:520;
  transition:background-color 160ms ease, color 160ms ease, transform 160ms ease;
}
.nav-item:hover { background:var(--sidebar-soft); color:var(--text); }
.nav-item.active { background:var(--brand-soft); color:var(--brand-strong); font-weight:650; }
.nav-item.active::after {
  content:"";
  width:6px;
  height:6px;
  margin-left:auto;
  border-radius:50%;
  background:var(--brand);
  box-shadow:0 0 0 4px color-mix(in oklab, var(--brand) 14%, transparent);
}
.nav-icon { display:grid; width:20px; height:20px; flex:0 0 20px; place-items:center; opacity:.9; }
.nav-icon svg { width:19px; height:19px; }
.sidebar-close { display:none; position:absolute; top:14px; right:14px; }
.sidebar-foot {
  display:flex;
  flex-direction:column;
  gap:7px;
  margin-top:auto;
  padding:15px 10px 4px;
  border-top:1px solid color-mix(in oklab, var(--line) 75%, transparent);
  color:var(--muted);
  font-size:11px;
}
.sidebar-foot .foot-line { display:flex; align-items:center; gap:7px; }
.sidebar-foot strong { color:var(--text); font-weight:600; }
.foot-badge { margin-left:auto; padding:2px 7px; border-radius:999px; background:var(--field); font-size:9.5px; letter-spacing:.08em; }
.sidebar-help {
  display:flex;
  align-items:center;
  gap:8px;
  width:100%;
  margin:0 0 9px;
  padding:8px 10px;
  border:1px dashed color-mix(in oklab, var(--brand) 38%, var(--line));
  border-radius:11px;
  background:color-mix(in oklab, var(--brand) 6%, transparent);
  color:var(--text);
  font:inherit;
  font-size:11.5px;
  text-align:left;
  cursor:pointer;
}
.sidebar-help:hover { border-color:var(--brand); background:color-mix(in oklab, var(--brand) 12%, transparent); }
.sidebar-help svg { width:16px; height:16px; flex:0 0 16px; color:var(--brand); }

.main {
  flex:1;
  min-width:0;
  height:calc(100vh - 28px);
  height:calc(100dvh - 28px);
  overflow:auto;
  border:1px solid color-mix(in oklab, var(--line) 70%, transparent);
  border-radius:22px;
  background:color-mix(in oklab, var(--surface) 82%, var(--bg));
  box-shadow:var(--shadow-soft);
  scrollbar-gutter:stable;
}
.topbar {
  position:sticky;
  top:0;
  z-index:20;
  display:flex;
  align-items:center;
  justify-content:space-between;
  gap:18px;
  height:68px;
  padding:0 28px;
  border-bottom:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  background:color-mix(in oklab, var(--surface) 82%, transparent);
  backdrop-filter:blur(18px) saturate(115%);
}
.topbar-left { display:flex; min-width:0; align-items:center; gap:10px; }
.status-pill {
  display:inline-flex;
  align-items:center;
  gap:8px;
  min-height:36px;
  padding:7px 13px;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:999px;
  background:var(--field);
  color:var(--muted);
  font-size:12.5px;
  white-space:nowrap;
}
.status { display:flex; align-items:center; gap:8px; color:var(--muted); font-size:12.5px; }
.topbar .right { display:flex; align-items:center; gap:10px; color:var(--muted); font-size:12px; }
.top-stat {
  display:inline-flex;
  align-items:center;
  gap:5px;
  padding:5px 9px;
  border-radius:999px;
  background:color-mix(in oklab, var(--field) 82%, transparent);
  white-space:nowrap;
}
.top-stat em { color:var(--muted); font-style:normal; }
.top-stat strong { color:var(--text); font-weight:650; }
.icon-btn {
  display:inline-flex;
  width:40px;
  height:40px;
  flex:0 0 40px;
  align-items:center;
  justify-content:center;
  padding:0;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:50%;
  background:var(--surface-strong);
  color:var(--muted);
  cursor:pointer;
  transition:background-color 160ms ease, color 160ms ease, border-color 160ms ease;
}
.icon-btn:hover { border-color:color-mix(in oklab, var(--brand) 32%, var(--line)); color:var(--brand); }
.icon-btn svg { width:18px; height:18px; }
.icon-btn.is-busy { position:relative; pointer-events:none; color:transparent !important; cursor:progress; }
.icon-btn.is-busy > * { opacity:0; }
.icon-btn.is-busy:disabled { opacity:1; }
.icon-btn.is-busy::after {
  content:"";
  position:absolute;
  left:50%;
  top:50%;
  width:14px;
  height:14px;
  margin:-8px 0 0 -8px;
  border:2px solid color-mix(in oklab, var(--muted) 28%, transparent);
  border-top-color:var(--text);
  border-radius:50%;
  animation:btn-spin .7s linear infinite;
}
.mobile-menu { display:none; }
.sidebar .sidebar-close { display:none; }
.theme-toggle .moon { display:none; }
:root[data-theme="dark"] .theme-toggle .sun { display:none; }
:root[data-theme="dark"] .theme-toggle .moon { display:block; }
.nav-backdrop {
  display:none;
  position:fixed;
  inset:0;
  z-index:70;
  background:rgba(8,15,10,.42);
  opacity:0;
  pointer-events:none;
  backdrop-filter:blur(4px);
  transition:opacity 220ms ease;
}

.dot { display:inline-block; width:8px; height:8px; flex:0 0 8px; border-radius:50%; background:var(--idle-text); }
.dot.ok { background:var(--ok); box-shadow:0 0 0 4px color-mix(in oklab, var(--ok) 13%, transparent); }
.dot.busy { background:var(--brand); box-shadow:0 0 0 4px color-mix(in oklab, var(--brand) 14%, transparent); animation:pulse 1.4s infinite; }
.dot.warn { background:var(--warn); box-shadow:0 0 0 4px color-mix(in oklab, var(--warn) 13%, transparent); }
.dot.bad { background:var(--bad); box-shadow:0 0 0 4px color-mix(in oklab, var(--bad) 13%, transparent); }
@keyframes pulse { 0%,100% { opacity:1; } 50% { opacity:.4; } }

.content { width:100%; max-width:1500px; margin:0 auto; padding:30px 32px 48px; }
.page-head { display:flex; align-items:flex-end; justify-content:space-between; gap:20px; margin-bottom:26px; }
.page-head h1 { margin:0; font-size:32px; font-weight:700; line-height:1.18; letter-spacing:-.045em; }
.page-head p { max-width:680px; margin:8px 0 0; color:var(--muted); font-size:14px; line-height:1.65; }
.eyebrow {
  display:inline-flex;
  align-items:center;
  gap:7px;
  margin-bottom:10px;
  color:var(--brand);
  font-size:11px;
  font-weight:650;
  letter-spacing:.14em;
  text-transform:uppercase;
}
.eyebrow-dot { width:6px; height:6px; border-radius:50%; background:var(--brand); }

.grid { display:grid; align-items:start; gap:16px; }
.grid.cols-4 { grid-template-columns:repeat(4,minmax(0,1fr)); }
.grid.cols-3 { grid-template-columns:repeat(3,minmax(0,1fr)); }
.grid.cols-2 { grid-template-columns:repeat(2,minmax(0,1fr)); }

.card {
  padding:22px;
  border:1px solid color-mix(in oklab, var(--line) 78%, transparent);
  border-radius:22px;
  background:var(--surface-strong);
  box-shadow:var(--shadow-soft);
}
.card h2, .card h3 { margin:0 0 5px; color:var(--text); font-size:18px; font-weight:650; line-height:1.35; letter-spacing:-.025em; }
.card .sub { margin:0 0 18px; color:var(--muted); font-size:13px; }
.section { margin-top:26px; }
.section-title { display:flex; align-items:center; justify-content:space-between; gap:12px; margin:0 0 12px; }
.section-title h2 { margin:0; font-size:19px; font-weight:650; letter-spacing:-.025em; }
.section-title a { color:var(--muted); font-weight:550; }
.section-title a:hover { color:var(--brand); }

.stat-card {
  position:relative;
  display:flex;
  flex-direction:column;
  min-height:158px;
  overflow:hidden;
  justify-content:space-between;
}
.stat-card > * { position:relative; z-index:1; }
.stat-card::after {
  content:"";
  position:absolute;
  right:-44px;
  bottom:-76px;
  width:178px;
  height:178px;
  border-radius:50%;
  background:color-mix(in oklab, var(--brand-soft) 85%, transparent);
  pointer-events:none;
}
.stat-card:first-child {
  border-color:transparent;
  background:linear-gradient(145deg,#3d624b 0%,#567c63 100%);
  color:#f5faf6;
  box-shadow:0 18px 38px rgba(45,76,55,.18);
}
.stat-card:first-child::after { width:210px; height:210px; right:-70px; bottom:-94px; background:rgba(255,255,255,.10); }
.stat-card:first-child .stat-label, .stat-card:first-child .stat-foot { color:rgba(245,250,246,.72); }
.stat-card:first-child .stat-label span:last-child { color:rgba(245,250,246,.9); }
.stat-card:first-child .stat-value { color:#fff; }
.stat-label { display:flex; justify-content:space-between; gap:12px; color:var(--muted); font-size:12px; }
.stat-label span:last-child { font-weight:600; letter-spacing:.04em; }
.stat-value { margin-top:16px; font-size:36px; font-weight:700; line-height:1.05; letter-spacing:-.06em; }
.stat-foot { margin-top:10px; color:var(--muted); font-size:11.5px; }

.quick-card {
  position:relative;
  overflow:hidden;
  background:
    radial-gradient(ellipse at 100% 100%, color-mix(in oklab, var(--brand) 16%, transparent), transparent 50%),
    linear-gradient(145deg, color-mix(in oklab, var(--brand-soft) 72%, var(--surface-strong)), var(--surface-strong) 58%);
}
.quick-card::after {
  content:"";
  position:absolute;
  right:-92px;
  bottom:-130px;
  width:330px;
  height:330px;
  border-radius:50%;
  background:repeating-radial-gradient(circle at center, color-mix(in oklab, var(--brand) 20%, transparent) 0 1px, transparent 1px 13px);
  opacity:.55;
  pointer-events:none;
}
.quick-card > * { position:relative; z-index:1; }
.quick-card h2 { font-size:24px; letter-spacing:-.035em; }
.quick-card .sub { max-width:760px; }

label.field { display:block; margin:0 0 7px; color:var(--muted); font-size:12.5px; font-weight:550; }
input[type=text], input[type=password], input[type=number], input[type=url], textarea, select {
  width:100%;
  min-height:44px;
  padding:10px 13px;
  border:1px solid color-mix(in oklab, var(--line) 82%, transparent);
  border-radius:14px;
  background:var(--field);
  color:var(--text);
  font:inherit;
  outline:none;
  transition:border-color 160ms ease, box-shadow 160ms ease, background-color 160ms ease;
}
input::placeholder, textarea::placeholder { color:color-mix(in oklab, var(--muted) 72%, transparent); }
input:focus, textarea:focus, select:focus {
  border-color:color-mix(in oklab, var(--brand) 48%, var(--line));
  background:var(--surface-strong);
  box-shadow:0 0 0 4px color-mix(in oklab, var(--brand) 12%, transparent);
}
textarea { min-height:120px; resize:vertical; border-radius:16px; }
.form-grid { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:16px 18px; }
.form-grid .full { grid-column:1 / -1; }
.field-row { margin-bottom:16px; }

/* 系统设置：左侧分组导航 + 单面板内容，避免长页面里十几个卡片并排 */
.settings-shell {
  display:grid;
  grid-template-columns:minmax(180px,220px) minmax(0,1fr);
  align-items:start;
  gap:18px;
}
.settings-nav {
  position:sticky;
  top:18px;
  z-index:2;
  display:flex;
  flex-direction:column;
  gap:4px;
  padding:8px;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:18px;
  background:color-mix(in oklab, var(--surface) 86%, var(--bg));
  box-shadow:var(--shadow-soft);
}
.settings-nav button,
.settings-nav .settings-nav-link {
  display:flex;
  align-items:center;
  justify-content:flex-start;
  gap:9px;
  width:100%;
  min-height:42px;
  padding:9px 11px;
  border:0;
  border-radius:12px;
  background:transparent;
  color:var(--muted);
  font:inherit;
  font-size:13px;
  font-weight:600;
  text-align:left;
  text-decoration:none;
  cursor:pointer;
  transition:background-color 160ms ease, color 160ms ease;
}
.settings-nav button:hover,
.settings-nav .settings-nav-link:hover { background:var(--sidebar-soft); color:var(--text); }
.settings-nav button[aria-selected="true"],
.settings-nav .settings-nav-link[aria-selected="true"] {
  background:var(--brand-soft);
  color:var(--brand-strong);
}
.settings-nav button .settings-nav-dot,
.settings-nav .settings-nav-link .settings-nav-dot {
  width:7px;
  height:7px;
  flex:0 0 7px;
  border-radius:50%;
  background:currentColor;
  opacity:.65;
}
.settings-nav button[aria-selected="true"] .settings-nav-dot,
.settings-nav .settings-nav-link[aria-selected="true"] .settings-nav-dot { opacity:1; background:var(--brand); }
.settings-nav-hint {
  margin:8px 4px 4px;
  padding-top:10px;
  border-top:1px solid color-mix(in oklab, var(--line) 70%, transparent);
  color:var(--muted);
  font-size:10.5px;
  line-height:1.55;
}
.settings-content { min-width:0; }
.settings-panel { display:none; }
.settings-panel.is-active { display:block; animation:settings-panel-in 160ms ease both; }
.settings-panel > .card + .card,
.settings-panel > .card + .settings-stack,
.settings-panel > .settings-stack + .card { margin-top:14px; }
.settings-stack { display:flex; flex-direction:column; gap:14px; }
.settings-panel-head { margin:0 0 14px; }
.settings-panel-head h2 { margin:0 0 5px; font-size:20px; letter-spacing:-.03em; }
.settings-panel-head p { margin:0; color:var(--muted); font-size:13px; line-height:1.6; }
.settings-summary { display:flex; flex-wrap:wrap; gap:8px; margin-top:14px; }
.settings-chip {
  display:inline-flex;
  align-items:center;
  gap:6px;
  min-height:28px;
  padding:5px 10px;
  border:1px solid color-mix(in oklab, var(--line) 76%, transparent);
  border-radius:999px;
  background:color-mix(in oklab, var(--field) 72%, transparent);
  color:var(--muted);
  font-size:11.5px;
  font-weight:550;
}
.settings-chip strong { color:var(--text); font-weight:650; }
.settings-group-title {
  display:flex;
  align-items:center;
  justify-content:space-between;
  gap:12px;
  margin:0 0 3px;
}
.settings-group-title h3 { margin:0; color:var(--text); font-size:15px; font-weight:650; }
.settings-group-title .muted { margin:0; font-size:11.5px; }
.settings-block { margin:0; }
.settings-block .sub { margin-bottom:14px; }
.settings-note {
  margin:12px 0 0;
  padding:10px 12px;
  border:1px solid color-mix(in oklab, var(--line) 74%, transparent);
  border-radius:12px;
  background:color-mix(in oklab, var(--field) 58%, transparent);
  color:var(--muted);
  font-size:11.5px;
  line-height:1.6;
}
.settings-savebar {
  display:flex;
  flex-wrap:wrap;
  align-items:center;
  gap:10px;
  margin-top:16px;
  padding:12px 14px;
  border:1px solid color-mix(in oklab, var(--line) 78%, transparent);
  border-radius:16px;
  background:color-mix(in oklab, var(--surface-strong) 90%, transparent);
  box-shadow:0 8px 22px rgba(35,55,42,.06);
}
.settings-savebar .btn { flex:0 0 auto; }
.settings-savebar .muted { flex:1 1 240px; margin:0; }
.user-list { display:flex; flex-direction:column; gap:8px; }
.user-row {
  display:flex;
  align-items:center;
  justify-content:space-between;
  gap:12px;
  padding:10px 12px;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:12px;
  background:color-mix(in oklab, var(--surface) 72%, transparent);
}
.user-row-main { display:flex; flex-direction:column; gap:2px; min-width:0; }
.user-row-main strong { font-size:14px; }
.user-row-actions { display:flex; align-items:center; gap:8px; flex-wrap:wrap; justify-content:flex-end; }
.user-edit { margin:0; }
.user-edit summary { list-style:none; cursor:pointer; }
.user-edit[open] { flex:1 1 100%; order:2; }
.user-edit[open] form { margin-top:8px; }
.user-row form { margin:0; }
@media (max-width:640px) {
  .user-row { align-items:flex-start; }
}
.settings-action-row { display:flex; flex-wrap:wrap; align-items:center; gap:8px; margin-top:14px; }
.settings-connection-grid {
  display:grid;
  grid-template-columns:repeat(2,minmax(0,1fr));
  gap:10px;
  margin-top:14px;
}
.settings-connection {
  padding:11px 13px;
  border:1px solid color-mix(in oklab, var(--line) 74%, transparent);
  border-radius:12px;
  background:color-mix(in oklab, var(--field) 52%, transparent);
}
.settings-connection span { display:block; margin-bottom:5px; color:var(--muted); font-size:11px; }
.settings-connection code { color:var(--brand-strong); font-size:11.5px; word-break:break-all; }
@keyframes settings-panel-in {
  from { opacity:0; transform:translateY(4px); }
  to { opacity:1; transform:none; }
}

.btn {
  display:inline-flex;
  min-height:38px;
  align-items:center;
  justify-content:center;
  gap:7px;
  padding:8px 16px;
  border:1px solid color-mix(in oklab, var(--line) 88%, transparent);
  border-radius:999px;
  background:var(--surface-strong);
  color:var(--text);
  font:inherit;
  font-size:13px;
  font-weight:600;
  white-space:nowrap;
  cursor:pointer;
  transition:background-color 160ms ease, border-color 160ms ease, color 160ms ease, transform 160ms ease;
}
.btn:hover { border-color:color-mix(in oklab, var(--brand) 30%, var(--line)); background:color-mix(in oklab, var(--brand-soft) 42%, var(--surface-strong)); color:var(--brand-strong); }
.btn.primary { border-color:transparent; background:var(--brand); color:var(--brand-ink); box-shadow:0 8px 18px color-mix(in oklab, var(--brand) 24%, transparent); }
.btn.primary:hover { background:var(--brand-strong); color:var(--brand-ink); }
.btn.danger { border-color:color-mix(in oklab, var(--bad) 26%, var(--line)); color:var(--bad); }
.btn.danger:hover { background:var(--bad-soft); color:var(--bad); }
.btn.small { min-height:30px; padding:5px 10px; font-size:12px; }
.btn:disabled { opacity:.5; cursor:not-allowed; transform:none; }
.btn.is-busy, .btn.is-busy:hover { position:relative; pointer-events:none; cursor:progress; }
.btn.is-busy:disabled { opacity:1; }
.btn.is-busy { color:transparent !important; text-shadow:none; }
.btn.is-busy > * { opacity:0; }
.btn.is-busy::after {
  content:"";
  position:absolute;
  left:50%;
  top:50%;
  width:14px;
  height:14px;
  margin:-8px 0 0 -8px;
  border:2px solid color-mix(in oklab, var(--muted) 28%, transparent);
  border-top-color:var(--text);
  border-radius:50%;
  animation:btn-spin .7s linear infinite;
}
.btn.primary.is-busy::after {
  border-color:color-mix(in oklab, var(--brand-ink) 30%, transparent);
  border-top-color:var(--brand-ink);
}
.btn.danger.is-busy::after {
  border-color:color-mix(in oklab, var(--bad) 26%, transparent);
  border-top-color:var(--bad);
}
@keyframes btn-spin { to { transform:rotate(360deg); } }

/* 顶部路由进度条：PJAX 切页或表单提交时给出即时反馈 */
.route-progress {
  position:fixed;
  inset:0 0 auto 0;
  z-index:9999;
  height:2px;
  overflow:hidden;
  pointer-events:none;
  opacity:0;
  transition:opacity 140ms ease;
}
.route-progress::before {
  content:"";
  position:absolute;
  top:0;
  bottom:0;
  left:0;
  width:38%;
  border-radius:999px;
  background:linear-gradient(90deg, transparent, var(--brand) 45%, var(--brand-strong));
  transform:translateX(-100%);
}
html.pjax-loading .route-progress { opacity:1; }
html.pjax-loading .route-progress::before { animation:route-slide 1.05s cubic-bezier(.45,.05,.35,1) infinite; }
html.pjax-loading body { cursor:progress; }
@keyframes route-slide {
  0% { transform:translateX(-100%) scaleX(.55); }
  60% { transform:translateX(130%) scaleX(1); }
  100% { transform:translateX(320%) scaleX(.5); }
}
.actions { display:flex; flex-wrap:wrap; align-items:center; gap:9px; }
.toolbar { display:flex; flex-wrap:wrap; align-items:center; justify-content:space-between; gap:12px; margin-bottom:16px; }
.toolbar form { display:flex; flex-wrap:wrap; align-items:center; gap:8px; }
.toolbar select { width:auto; min-width:200px; max-width:100%; }
.filters { display:flex; flex-wrap:wrap; gap:6px; }
.chip {
  padding:6px 12px;
  border:1px solid color-mix(in oklab, var(--line) 78%, transparent);
  border-radius:999px;
  background:var(--surface-strong);
  color:var(--muted);
  font-size:12.5px;
}
.chip:hover { color:var(--brand); border-color:color-mix(in oklab, var(--brand) 28%, var(--line)); }
.chip.active { border-color:transparent; background:var(--brand-soft); color:var(--brand-strong); font-weight:650; }

table { width:100%; border-collapse:collapse; }
.table-scroll { width:100%; overflow-x:auto; -webkit-overflow-scrolling:touch; }
.table-scroll table { min-width:680px; }
th {
  padding:10px 10px;
  border-bottom:1px solid var(--line);
  color:var(--muted);
  font-size:10.5px;
  font-weight:650;
  letter-spacing:.1em;
  text-align:left;
  text-transform:uppercase;
  white-space:nowrap;
}
td { padding:13px 10px; border-bottom:1px solid color-mix(in oklab, var(--line) 62%, transparent); font-size:13px; vertical-align:middle; }
tr:last-child td { border-bottom:0; }
tbody tr { transition:background-color 140ms ease; }
tbody tr:hover td { background:var(--row-hover); }

.badge {
  display:inline-flex;
  align-items:center;
  padding:4px 9px;
  border-radius:999px;
  font-size:11px;
  font-weight:650;
  letter-spacing:.01em;
  white-space:nowrap;
}
.badge.ok { background:var(--ok-soft); color:var(--ok); }
.badge.bad { background:var(--bad-soft); color:var(--bad); }
.badge.busy { background:var(--brand-soft); color:var(--brand-strong); }
.badge.warn { background:var(--warn-soft); color:var(--warn); }
.badge.muted, .badge.idle { background:var(--idle); color:var(--idle-text); }
.progress { display:flex; min-width:150px; align-items:center; gap:9px; }
.progress-track { flex:1; min-width:60px; height:6px; overflow:hidden; border-radius:99px; background:var(--idle); }
.progress-fill { height:100%; border-radius:99px; background:linear-gradient(90deg,#7fa88a,var(--brand)); transition:width .4s ease; }
.progress-text { color:var(--muted); font-size:11px; white-space:nowrap; }

.muted { color:var(--muted); }
.small { font-size:12px; }
.mono { font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace; font-size:12px; }
.truncate { max-width:320px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
.alert { margin-bottom:16px; padding:12px 16px; border:1px solid transparent; border-radius:16px; font-size:13px; }
.alert.success { border-color:color-mix(in oklab, var(--ok) 18%, transparent); background:var(--ok-soft); color:var(--ok); }
.alert.error { border-color:color-mix(in oklab, var(--bad) 18%, transparent); background:var(--bad-soft); color:var(--bad); }
.empty { padding:52px 16px; color:var(--muted); text-align:center; }
.empty-icon { display:grid; width:64px; height:64px; margin:0 auto 14px; place-items:center; border-radius:50%; background:var(--field); color:var(--brand); font-size:26px; }
.empty-title { margin:0 0 3px; color:var(--text); font-weight:650; }
.empty-hint { margin:0; font-size:12.5px; }
.kv { display:grid; grid-template-columns:132px 1fr; gap:10px 14px; margin:0; font-size:13px; }
.kv dt { color:var(--muted); }
.kv dd { margin:0; min-width:0; overflow-wrap:anywhere; }
.tabs { display:flex; gap:20px; margin-bottom:16px; border-bottom:1px solid var(--line); }
.tab { padding:9px 2px; border-bottom:2px solid transparent; color:var(--muted); font-size:13px; }
.tab.active { border-bottom-color:var(--brand); color:var(--brand-strong); font-weight:650; }

details.batch {
  margin-bottom:10px;
  overflow:hidden;
  border:1px solid color-mix(in oklab, var(--line) 78%, transparent);
  border-radius:18px;
  background:var(--surface-strong);
}
details.batch summary { display:flex; align-items:center; gap:12px; padding:14px 16px; list-style:none; cursor:pointer; }
details.batch summary::-webkit-details-marker { display:none; }
details.batch[open] summary { border-bottom:1px solid var(--line); }
.batch-name { font-weight:650; }
.batch-toolbar { display:flex; flex-wrap:wrap; gap:8px; padding:10px 16px 0; }
.task-bulk-bar { display:flex; align-items:center; flex-wrap:wrap; gap:12px; margin:4px 0 12px; padding:10px 12px; border:1px solid color-mix(in oklab, var(--line) 80%, transparent); border-radius:14px; background:var(--field); }
.task-select-all-label { display:inline-flex; align-items:center; gap:7px; color:var(--muted); font-size:12px; cursor:pointer; }
.task-select, #task-select-all { accent-color:var(--brand); width:15px; height:15px; }
.sr-only { position:absolute; width:1px; height:1px; padding:0; margin:-1px; overflow:hidden; clip:rect(0,0,0,0); white-space:nowrap; border:0; }
.pill { padding:3px 8px; border-radius:999px; background:var(--field); color:var(--muted); font-size:11px; }
.pill.ok { background:var(--brand-soft); color:var(--brand-strong); }

.source-admin summary { display:flex; align-items:center; gap:10px; list-style:none; cursor:pointer; }
.source-admin summary::-webkit-details-marker { display:none; }
.source-preview { margin-top:12px; padding:13px 15px; border:1px solid var(--line); border-radius:14px; background:var(--field); }
.source-preview-head { display:flex; align-items:center; gap:8px; margin-bottom:10px; }
.source-preview .kv { grid-template-columns:88px 1fr; gap:7px 12px; }
.manual-search-form { display:inline-flex; align-items:center; gap:6px; flex-wrap:wrap; }
.search-form { display:flex; gap:10px; align-items:center; margin:4px 0 14px; }
.search-form input[type="search"] { flex:1; min-width:0; min-height:42px; padding:10px 14px; border-radius:14px; font-size:14px; }
.search-form .btn { min-height:42px; flex:0 0 auto; }
.manual-search-form select { width:auto; min-height:32px; padding:5px 26px 5px 10px; border-radius:999px; font-size:11.5px; }
.manual-search-form input[type="text"] { width:150px; min-height:32px; padding:5px 10px; border-radius:999px; font-size:11.5px; }
.test-search-results:empty { display:none; }
.test-search-results { margin-top:12px; }
.test-search-head { margin-bottom:7px; }
.test-track-row { display:flex; align-items:center; justify-content:space-between; gap:10px; padding:9px 10px; border:1px solid color-mix(in oklab,var(--line) 75%,transparent); border-radius:12px; background:var(--field); margin-top:7px; }
.test-track-meta { min-width:0; }
.test-track-meta strong { display:block; font-size:12px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
.test-track-meta span { display:block; margin-top:2px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
.test-track-row .actions { flex:0 0 auto; margin:0; }
.manual-result:empty { display:none; }
.manual-result { margin-top:12px; }
.manual-report { padding:13px; border:1px solid color-mix(in oklab,var(--line) 80%,transparent); border-radius:14px; background:var(--field); }
.manual-report-head { display:flex; align-items:flex-start; justify-content:space-between; gap:10px; margin-bottom:9px; }
.manual-report-head strong { display:block; font-size:12.5px; }
.manual-report-head span { display:block; margin-top:2px; }
.manual-report table { min-width:0; }
.manual-report th, .manual-report td { padding:7px 6px; font-size:11px; }
.manual-report .table-scroll { overflow-x:auto; }
.qr-box { display:flex; align-items:center; gap:18px; padding:16px; border:1px dashed color-mix(in oklab, var(--line-strong) 88%, transparent); border-radius:18px; background:var(--field); }
.qr-url { color:var(--muted); font-size:12px; word-break:break-all; }
.inline-form { display:inline; }
.nowrap { white-space:nowrap; }
.hide-sm { display:inline-flex; }
.htmx-indicator { opacity:0; transition:opacity .2s ease; }
.htmx-request .htmx-indicator, .htmx-request.htmx-indicator { opacity:1; }

.account-cell { display:flex; align-items:center; gap:12px; min-width:190px; }
.account-cell strong { display:block; line-height:1.3; }
.selection-box { padding:16px; border:1px solid color-mix(in oklab,var(--line) 82%,transparent); border-radius:18px; background:var(--field); }
.selection-title { display:flex; align-items:center; justify-content:space-between; gap:10px; margin-bottom:10px; }
.selection-form { display:flex; align-items:center; gap:8px; }
.selection-form select { flex:1; min-width:0; background:var(--surface-strong); }
.selection-box p { margin:9px 0 0; }

.tab span { display:inline-flex; min-width:20px; height:20px; margin-left:7px; align-items:center; justify-content:center; padding:0 6px; border-radius:999px; background:var(--idle); color:var(--idle-text); font-size:10.5px; font-weight:650; }
.tab.active span { background:var(--brand-soft); color:var(--brand-strong); }
.playlist-card-wrap { display:flex; min-width:0; flex-direction:column; }
.playlist-card-wrap .playlist-card { flex:1; }
.playlist-card-actions { display:flex; gap:6px; padding:8px 2px 0; flex-wrap:wrap; }
.playlist-card-actions .inline-form { flex:1; min-width:0; }
.playlist-card-actions .btn { width:100%; }
.playlist-section-actions { display:flex; gap:8px; align-items:center; flex-wrap:wrap; }
.track-toolbar { display:flex; align-items:center; gap:12px; margin-bottom:12px; flex-wrap:wrap; }
.track-toolbar .inline-form { display:flex; align-items:center; gap:8px; }
.table-scroll .check { width:34px; text-align:center; }
.table-scroll .check input { accent-color:var(--brand); }
.track-download { color:var(--brand); }
.matrix-targets { display:flex; flex-wrap:wrap; gap:8px; margin-bottom:10px; }
.matrix-target-chip { display:inline-flex; align-items:center; gap:7px; padding:7px 11px; border:1px solid var(--line); border-radius:999px; background:var(--field); color:var(--text); font-size:12.5px; cursor:pointer; }
.matrix-target-chip input { accent-color:var(--brand); }
.matrix-custom { display:flex; gap:8px; flex-wrap:wrap; }
.matrix-custom select, .matrix-custom input { max-width:230px; }
.matrix-summary { margin:14px 0 10px; color:var(--muted); font-size:12px; }
.matrix-table table { min-width:760px; }
.matrix-table th, .matrix-table td { text-align:center; vertical-align:middle; }
.matrix-table th:first-child, .matrix-table td:first-child { text-align:left; }
.matrix-cell { display:inline-flex; min-width:42px; align-items:center; justify-content:center; padding:3px 7px; border-radius:7px; font-size:11.5px; font-weight:600; }
.matrix-cell.ok { background:var(--ok-soft); color:var(--ok); }
.matrix-cell.bad { background:var(--bad-soft); color:var(--bad); }
.matrix-cell.muted { background:var(--idle); color:var(--idle-text); }
.playlist-grid { display:grid; grid-template-columns:repeat(auto-fill,minmax(178px,1fr)); gap:16px; }
.playlist-card { display:flex; min-width:0; flex-direction:column; overflow:hidden; border:1px solid color-mix(in oklab,var(--line) 78%,transparent); border-radius:20px; background:var(--surface-strong); box-shadow:0 2px 9px color-mix(in oklab,var(--shadow-soft) 42%,transparent); transition:transform .18s ease, box-shadow .18s ease, border-color .18s ease; }
.playlist-card:hover { transform:translateY(-2px); border-color:color-mix(in oklab,var(--brand) 26%,var(--line)); box-shadow:0 14px 28px color-mix(in oklab,var(--shadow-soft) 65%,transparent); }
.playlist-cover-wrap { position:relative; aspect-ratio:1/1; overflow:hidden; background:linear-gradient(145deg,var(--brand-soft),var(--field)); }
.playlist-cover { width:100%; height:100%; object-fit:cover; display:block; }
.playlist-cover-fallback { width:100%; height:100%; display:grid; place-items:center; color:var(--brand); background:linear-gradient(145deg,var(--brand-soft),var(--field)); }
.playlist-cover-fallback svg { width:38%; height:38%; opacity:.72; }
.playlist-card-body { display:flex; min-width:0; flex-direction:column; gap:7px; padding:13px 14px 14px; }
.playlist-card-top { display:flex; align-items:center; justify-content:space-between; gap:6px; }
.playlist-card h3 { margin:0; overflow:hidden; color:var(--text); font-size:14px; font-weight:650; line-height:1.35; text-overflow:ellipsis; white-space:nowrap; }
.playlist-card p { margin:0; overflow:hidden; color:var(--muted); font-size:12px; text-overflow:ellipsis; white-space:nowrap; }
.playlist-sync { color:var(--muted); font-size:10.5px; }
.playlist-section + .playlist-section { margin-top:22px; padding-top:22px; border-top:1px solid var(--line); }
.playlist-section-title { display:flex; align-items:center; gap:10px; flex-wrap:wrap; }
.playlist-section-title h2 { margin:0; }
.account-chip { display:inline-flex; align-items:center; gap:8px; max-width:100%; padding:5px 10px 5px 6px; border:1px solid var(--line); border-radius:999px; background:var(--surface-strong); color:var(--muted); font-size:12px; }
.account-chip img, .account-dot { width:24px; height:24px; border-radius:50%; object-fit:cover; background:var(--brand-soft); }
.account-dot { display:grid; place-items:center; color:var(--brand); font-size:11px; }
.playlist-empty-inline { padding:26px 16px; border:1px dashed var(--line-strong); border-radius:16px; color:var(--muted); font-size:12.5px; text-align:center; }
.playlist-hero { display:flex; align-items:flex-start; gap:24px; margin-bottom:22px; padding:22px; border:1px solid color-mix(in oklab,var(--line) 80%,transparent); border-radius:24px; background:linear-gradient(135deg,var(--surface-strong),var(--field)); box-shadow:0 10px 30px color-mix(in oklab,var(--shadow-soft) 45%,transparent); }
.playlist-hero-cover { width:190px; height:190px; flex:none; border-radius:20px; object-fit:cover; background:var(--brand-soft); box-shadow:0 12px 24px color-mix(in oklab,var(--shadow-soft) 55%,transparent); }
.playlist-hero-copy { display:flex; min-width:0; flex:1; flex-direction:column; gap:9px; }
.playlist-hero-copy h2 { margin:0; font-size:clamp(24px,3vw,38px); line-height:1.12; letter-spacing:-.03em; }
.playlist-hero-meta { margin:0; color:var(--muted); font-size:13px; }
.playlist-hero-copy .actions { margin-top:5px; }
.playlist-hero-copy .actions form.inline-form { display:flex; align-items:center; gap:8px; }
.playlist-hero-copy .actions select { width:auto; min-width:132px; min-height:38px; padding-top:7px; padding-bottom:7px; }

@media (prefers-reduced-motion:no-preference) {
  body, .sidebar, .main, .card, .nav-item, .btn { transition:background-color 180ms ease, color 180ms ease, border-color 180ms ease; }
}
.track-play {
  display:inline-grid;
  width:28px;
  height:28px;
  margin-right:7px;
  place-items:center;
  border:1px solid color-mix(in oklab, var(--line) 82%, transparent);
  border-radius:50%;
  background:var(--surface-strong);
  color:var(--brand-strong);
  font-size:10px;
  cursor:pointer;
  vertical-align:middle;
}
.track-play:hover { border-color:var(--brand); background:var(--brand-soft); }
.track-index { white-space:nowrap; }
.track-index .mono { color:var(--muted); }

.audio-player {
  position:fixed;
  z-index:70;
  left:calc(50% + 112px);
  right:auto;
  bottom:16px;
  display:grid;
  grid-template-columns:48px minmax(120px,1.1fr) auto minmax(150px,1.5fr) auto auto;
  align-items:center;
  gap:14px;
  width:min(1020px, calc(100vw - 340px));
  padding:11px 14px;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:18px;
  background:color-mix(in oklab, var(--surface-strong) 94%, transparent);
  box-shadow:0 18px 50px rgba(20,35,26,.18);
  backdrop-filter:blur(18px) saturate(120%);
  transform:translateX(-50%);
}
.audio-player[hidden] { display:none; }
.audio-player.loading { opacity:.85; }
body.player-open .content { padding-bottom:132px; }
.player-cover {
  display:grid;
  width:48px;
  height:48px;
  place-items:center;
  overflow:hidden;
  border-radius:12px;
  background:var(--brand-soft);
  background-position:center;
  background-size:cover;
  color:var(--brand-strong);
  font-size:20px;
}
.player-cover.has-image { color:transparent; }
.player-meta { min-width:0; }
.player-meta strong { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; font-size:13px; font-weight:650; }
.player-meta span { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; margin-top:2px; }
.player-controls { display:flex; align-items:center; gap:5px; }
.player-toggle {
  display:grid;
  width:38px;
  height:38px;
  place-items:center;
  border:1px solid transparent;
  border-radius:50%;
  background:var(--brand);
  color:var(--brand-ink);
  font-size:15px;
  cursor:pointer;
  box-shadow:0 6px 14px color-mix(in oklab, var(--brand) 20%, transparent);
}
.player-toggle:hover { background:var(--brand-strong); }
.player-controls .icon-btn { width:30px; height:30px; font-size:20px; line-height:1; }
.player-timeline { display:flex; min-width:0; align-items:center; gap:8px; color:var(--muted); font-size:10.5px; }
.player-timeline span { flex:0 0 auto; font-variant-numeric:tabular-nums; }
#player-seek { flex:1; width:100%; accent-color:var(--brand); cursor:pointer; }
.player-volume { display:flex; align-items:center; gap:7px; color:var(--muted); font-size:10.5px; }
#player-volume { width:68px; accent-color:var(--brand); cursor:pointer; }
.player-close { flex:0 0 auto; color:var(--muted); }

.sync-progress {
  position:fixed;
  z-index:75;
  top:84px;
  right:22px;
  display:flex;
  width:min(360px, calc(100vw - 32px));
  flex-direction:column;
  gap:8px;
  pointer-events:none;
}
.sync-progress[hidden] { display:none; }
.sync-job {
  position:relative;
  padding:12px 14px;
  border:1px solid color-mix(in oklab, var(--line) 74%, transparent);
  border-radius:15px;
  background:color-mix(in oklab, var(--surface-strong) 95%, transparent);
  box-shadow:var(--shadow-soft);
  backdrop-filter:blur(16px);
  pointer-events:auto;
}
.sync-job-head { display:flex; align-items:center; gap:7px; }
.sync-close {
  margin-left:2px;
  width:20px;
  height:20px;
  padding:0;
  border:0;
  border-radius:999px;
  background:transparent;
  color:var(--muted);
  font-size:14px;
  line-height:1;
  cursor:pointer;
}
.sync-close:hover { background:var(--field); color:var(--text); }
.sync-job-head strong { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; font-size:12px; }
.sync-percent { margin-left:auto; color:var(--muted); font-size:10.5px; font-variant-numeric:tabular-nums; }
.sync-track { height:4px; margin:9px 0 7px; overflow:hidden; border-radius:99px; background:var(--field); }
.sync-fill { height:100%; border-radius:inherit; background:var(--brand); transition:width 300ms ease; }
.sync-job.failed .sync-fill { background:var(--bad); }
.sync-detail { overflow:hidden; color:var(--muted); font-size:10.5px; text-overflow:ellipsis; white-space:nowrap; }

.side-notice {
  position:fixed;
  z-index:96;
  right:22px;
  bottom:96px;
  width:min(380px, calc(100vw - 32px));
  padding:14px 16px;
  border:1px solid color-mix(in oklab, var(--line) 72%, transparent);
  border-radius:16px;
  background:color-mix(in oklab, var(--surface-strong) 96%, transparent);
  box-shadow:var(--shadow-soft);
  backdrop-filter:blur(16px);
}
.side-notice.success { border-color:color-mix(in oklab, var(--ok) 45%, var(--line)); }
.side-notice.error { border-color:color-mix(in oklab, var(--bad) 48%, var(--line)); }
.side-notice-head { display:flex; align-items:center; gap:8px; }
.side-notice-head strong { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; font-size:12.5px; }
.side-notice-close {
  margin-left:auto;
  width:22px;
  height:22px;
  padding:0;
  border:0;
  border-radius:999px;
  background:transparent;
  color:var(--muted);
  font-size:16px;
  line-height:1;
  cursor:pointer;
}
.side-notice-close:hover { background:var(--field); color:var(--text); }
.side-notice p { margin:8px 0 0; max-height:190px; overflow:auto; color:var(--muted); font-size:12px; line-height:1.65; white-space:pre-wrap; word-break:break-word; }

body.onboarding-open { overflow:hidden; }

.onboarding { position:fixed; inset:0; z-index:220; display:none; align-items:center; justify-content:center; padding:24px; }
.onboarding.open { display:flex; }
.onboarding-backdrop { position:absolute; inset:0; background:rgba(8,10,14,.58); backdrop-filter:blur(7px); }
.onboarding-panel {
  position:relative;
  width:min(560px, 100%);
  padding:30px;
  border:1px solid color-mix(in oklab, var(--brand) 24%, var(--line));
  border-radius:24px;
  background:color-mix(in oklab, var(--surface-strong) 97%, var(--bg));
  box-shadow:0 36px 90px rgba(0,0,0,.38);
  animation:onboarding-in 220ms ease-out;
}
@keyframes onboarding-in { from { opacity:0; transform:translateY(10px) scale(.985); } to { opacity:1; transform:none; } }
.onboarding-skip { position:absolute; top:13px; right:15px; padding:4px 7px; border:0; border-radius:8px; background:transparent; color:var(--muted); font:inherit; font-size:11px; cursor:pointer; }
.onboarding-skip:hover { background:var(--field); color:var(--text); }
.onboarding-kicker { color:var(--brand); font-size:10.5px; font-weight:700; letter-spacing:.16em; text-transform:uppercase; }
.onboarding-panel h2 { margin:9px 0 10px; font-size:24px; line-height:1.25; letter-spacing:-.02em; }
.onboarding-panel p { margin:0; color:var(--muted); font-size:13px; line-height:1.75; }
.onboarding-steps { display:flex; gap:6px; margin:20px 0 0; }
.onboarding-dot { height:4px; flex:1; border-radius:99px; background:var(--field); transition:background 200ms ease; }
.onboarding-dot.active { background:var(--brand); }
.onboarding-actions { display:flex; flex-wrap:wrap; align-items:center; justify-content:flex-end; gap:8px; margin-top:22px; }
.onboarding-actions .btn { text-decoration:none; }
.onboarding-hint { margin-right:auto; color:var(--muted); font-size:10.5px; }

@media (max-width:640px) {
  .onboarding { align-items:flex-end; padding:10px; }
  .onboarding-panel { padding:24px 20px 20px; border-radius:20px; }
  .onboarding-panel h2 { font-size:20px; }
  .onboarding-actions .btn { flex:1 1 auto; justify-content:center; }
  .onboarding-hint { display:none; }
}

@media (max-width:1280px) {
  .grid.cols-4 { grid-template-columns:repeat(2,minmax(0,1fr)); }
  .grid.cols-3 { grid-template-columns:repeat(2,minmax(0,1fr)); }
}
@media (max-width:1180px) {
  .layout { gap:0; padding:0; }
  .sidebar {
    position:fixed;
    top:0;
    left:0;
    z-index:80;
    width:min(280px,84vw);
    height:100vh;
    height:100dvh;
    border-radius:0 24px 24px 0;
    transform:translateX(-105%);
    transition:transform 240ms cubic-bezier(.2,.8,.2,1);
    padding:calc(14px + env(safe-area-inset-top)) calc(12px + env(safe-area-inset-right)) 12px calc(12px + env(safe-area-inset-left));
    box-shadow:0 24px 80px rgba(0,0,0,.26);
  }
  body.nav-open .sidebar { transform:translateX(0); }
  .nav-backdrop { display:block; }
  body.nav-open .nav-backdrop { opacity:1; pointer-events:auto; }
  .sidebar .sidebar-close { display:flex; }
  .main { width:100%; height:100vh; height:100dvh; border:0; border-radius:0; }
  .topbar { height:calc(64px + env(safe-area-inset-top)); padding:env(safe-area-inset-top) 16px 0; }
  .mobile-menu { display:flex; }
  .top-stat.hide-sm { display:none; }
  .content { padding:22px calc(16px + env(safe-area-inset-right)) 40px calc(16px + env(safe-area-inset-left)); }
  .page-head { align-items:flex-start; flex-direction:column; gap:14px; margin-bottom:22px; }
  .page-head h1 { font-size:28px; }
  .page-head p { font-size:13px; }
  .section-title { align-items:flex-start; flex-direction:column; gap:4px; }
  .grid.cols-4, .grid.cols-3, .grid.cols-2 { grid-template-columns:1fr; }
  .form-grid { grid-template-columns:1fr; }
  .settings-shell { grid-template-columns:1fr; gap:12px; }
  .settings-nav {
    position:static;
    display:grid;
    grid-template-columns:repeat(3,minmax(0,1fr));
    gap:4px;
    overflow:visible;
  }
  .settings-nav button,
  .settings-nav .settings-nav-link { min-height:38px; justify-content:center; padding:8px 9px; text-align:center; }
  .settings-nav button .settings-nav-dot,
  .settings-nav .settings-nav-link .settings-nav-dot { display:none; }
  .settings-nav-hint { display:none; }
  .settings-connection-grid { grid-template-columns:1fr; }
  .playlist-grid { grid-template-columns:repeat(auto-fill,minmax(150px,1fr)); gap:12px; }
  .playlist-hero { flex-direction:column; padding:18px; }
  .playlist-hero-cover { width:min(70vw,220px); height:min(70vw,220px); }
  .stat-card { min-height:138px; }
  .stat-value { font-size:32px; }
  .card { padding:18px; border-radius:18px; }
  .quick-card h2 { font-size:21px; }
  .topbar .right { gap:8px; }
  .audio-player {
    left:12px;
    right:12px;
    bottom:12px;
    width:auto;
    grid-template-columns:42px minmax(0,1fr) auto 30px;
    grid-template-areas:"cover meta controls close" "timeline timeline timeline timeline";
    gap:10px;
    padding:10px 12px;
    transform:none;
  }
  .audio-player .player-cover { grid-area:cover; }
  .audio-player .player-meta { grid-area:meta; }
  .audio-player .player-controls { grid-area:controls; }
  .audio-player .player-timeline { grid-area:timeline; }
  .audio-player .player-close { grid-area:close; width:30px; height:30px; }
  .audio-player .player-volume { display:none; }
  .player-cover { width:42px; height:42px; }
  .sync-progress { top:74px; right:12px; }
  body.player-open .content { padding-bottom:174px; }
}
@media (max-width:640px) {
  .grid.cols-4, .grid.cols-3 { grid-template-columns:repeat(2,minmax(0,1fr)); gap:12px; }
  .settings-nav { grid-template-columns:repeat(2,minmax(0,1fr)); }
  .settings-savebar { bottom:8px; padding:10px 12px; }
  .stat-card { min-height:132px; padding:17px; }
  .stat-value { font-size:30px; }
  .top-stat:not(.hide-sm) { display:none; }
  .status-pill { max-width:calc(100vw - 150px); overflow:hidden; text-overflow:ellipsis; }
  .status { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  details.batch summary { flex-wrap:wrap; gap:8px; }
  .kv { grid-template-columns:1fr; gap:3px; }
  .kv dd { margin-bottom:8px; }
  .qr-box { flex-direction:column; align-items:flex-start; }

  /* 手机上不再强行把整张表压成横向长条，改为逐行卡片，避免歌名被挤成竖排。 */
  table { min-width:0; }
  .card:has(table) { overflow-x:visible; }
  .table-scroll.mobile-cards-wrap { overflow:visible; }
  table.mobile-cards { display:block; width:100%; min-width:0; }
  table.mobile-cards thead { display:none; }
  table.mobile-cards tbody { display:block; }
  table.mobile-cards tr {
    position:relative;
    display:block;
    padding:12px 14px;
    border:1px solid color-mix(in oklab, var(--line) 76%, transparent);
    border-radius:14px;
    background:var(--surface-strong);
  }
  table.mobile-cards tr + tr { margin-top:10px; }
  table.mobile-cards tr.has-check { padding-right:42px; }
  table.mobile-cards tbody tr:hover td { background:transparent; }
  table.mobile-cards td {
    display:flex;
    align-items:flex-start;
    justify-content:space-between;
    gap:14px;
    width:auto;
    min-width:0;
    padding:4px 0;
    border:0;
    font-size:12.5px;
    line-height:1.55;
    text-align:right;
    white-space:normal;
    overflow-wrap:anywhere;
  }
  table.mobile-cards td::before {
    content:attr(data-label);
    flex:0 0 78px;
    padding-top:1px;
    color:var(--muted);
    font-size:10.5px;
    font-weight:600;
    letter-spacing:.03em;
    text-align:left;
  }
  table.mobile-cards td[data-label=""]::before { display:none; }
  table.mobile-cards td > * { min-width:0; }
  table.mobile-cards td.cell-primary {
    display:block;
    margin:0 0 5px;
    padding:0 0 8px;
    border-bottom:1px dashed color-mix(in oklab, var(--line) 68%, transparent);
    text-align:left;
  }
  table.mobile-cards td.cell-primary::before { display:block; margin-bottom:2px; flex:none; }
  table.mobile-cards td.cell-primary strong { font-size:14px; }
  table.mobile-cards td.mobile-check {
    position:absolute;
    top:11px;
    right:11px;
    padding:0;
  }
  table.mobile-cards td.mobile-check::before { display:none; }
  table.mobile-cards td.mobile-check input { width:18px; height:18px; }
  table.mobile-cards td:empty { display:none; }
  table.mobile-cards .actions { justify-content:flex-end; }
  table.mobile-cards .progress { width:100%; min-width:0; }
  table.mobile-cards .progress-text { display:-webkit-box; overflow:hidden; white-space:normal; font-size:10.5px; -webkit-box-orient:vertical; -webkit-line-clamp:3; }
  table.mobile-cards .truncate { max-width:none; white-space:normal; overflow:visible; text-overflow:clip; }
  #playlist-tracks tr { padding-top:46px; }
  #playlist-tracks td[data-label="#"] {
    position:absolute;
    top:10px;
    left:12px;
    padding:0;
    align-items:center;
  }
  #playlist-tracks td[data-label="#"]::before { display:none; }
  #playlist-tracks td[data-label="#"] .track-play { margin-right:4px; }

  /* 两列歌单卡片：390px 下也不会再把封面拉成整屏宽。 */
  .playlist-grid { grid-template-columns:repeat(2,minmax(0,1fr)); gap:10px; }
  .playlist-card { border-radius:16px; }
  .playlist-card-body { gap:5px; padding:9px 10px 10px; }
  .playlist-card h3 { font-size:13px; }
  .playlist-card p { font-size:11px; }
  .playlist-sync { font-size:9.5px; }
  .playlist-card-actions { gap:5px; padding:6px 0 0; }
  .playlist-card-actions .btn { min-height:30px; padding:5px 8px; font-size:11.5px; }
  .playlist-hero-cover { width:min(58vw,190px); height:min(58vw,190px); }
  .playlist-hero-copy .actions { align-items:stretch; }
  .playlist-hero-copy .actions form.inline-form { flex-wrap:wrap; }
  .playlist-hero-copy .actions .btn,
  .playlist-hero-copy .actions select { flex:1 1 130px; min-width:0; }

  /* iOS Safari 对 16px 以下的输入框会在聚焦时自动放大页面。 */
  input[type=text], input[type=password], input[type=number], input[type=url], textarea, select { font-size:16px; }
  .toolbar select, .toolbar select[style], .form-grid select { width:100%; min-width:0 !important; }
  .form-grid .field-row { margin-bottom:12px; }

  body.player-open .content { padding-bottom:calc(174px + env(safe-area-inset-bottom)); }
  .audio-player { bottom:calc(12px + env(safe-area-inset-bottom)); }
}
/* fnOS 桌面以 iframe 打开时，窗口尺寸由父级决定：页面铺满可用区域，
   窄窗口自动收起侧栏，矮窗口压缩头部和卡片，避免出现横向裁切。 */
html.embedded, html.embedded body { width:100%; height:100%; overflow:hidden; }
html.embedded .layout { max-width:none; padding:8px; gap:10px; }
html.embedded .main { width:100%; }
html.embedded .content { overscroll-behavior:contain; }
@media (max-height:720px) {
  .topbar { height:56px; padding-left:14px; padding-right:14px; }
  .content { padding-top:16px; padding-bottom:30px; }
  .page-head { margin-bottom:16px; }
  .page-head h1 { font-size:26px; }
  .page-head p { margin-top:4px; }
  .stat-card { min-height:104px; padding:14px 16px; }
  .stat-value { font-size:28px; }
  .card { padding:16px; border-radius:18px; }
  .sync-progress { top:64px; }
}
/* 登录 / 初始化页面 */
body.auth-page {
  min-height:100vh;
  min-height:100dvh;
  display:grid;
  place-items:center;
  padding:24px;
  background-color:var(--bg);
  background-image:
    radial-gradient(ellipse at 100% 0%, var(--glow), transparent 52%),
    radial-gradient(ellipse at 0% 100%, color-mix(in oklab, var(--glow) 60%, transparent), transparent 48%);
}
.auth-shell { width:min(460px,100%); }
.auth-card {
  padding:30px;
  border:1px solid var(--line);
  border-radius:24px;
  background:color-mix(in oklab, var(--surface-strong) 94%, transparent);
  box-shadow:var(--shadow);
  backdrop-filter:blur(18px) saturate(115%);
}
.auth-brand { display:flex; align-items:center; gap:11px; margin-bottom:24px; }
.auth-brand > div { display:flex; flex-direction:column; line-height:1.25; }
.auth-brand strong { font-size:16px; letter-spacing:-.02em; }
.auth-brand span:not(.auth-logo) { color:var(--muted); font-size:12px; }
.auth-logo {
  display:grid; place-items:center; width:42px; height:42px; border-radius:14px;
  background:var(--brand); color:var(--brand-ink); font-size:22px; font-weight:700;
  box-shadow:0 8px 20px color-mix(in oklab, var(--brand) 22%, transparent);
}
.auth-card h1 { margin:0 0 6px; font-size:26px; letter-spacing:-.035em; }
.auth-card .sub { margin:0 0 20px; color:var(--muted); font-size:13px; }
.auth-hint { margin:18px 0 0; padding-top:16px; border-top:1px solid var(--line); color:var(--muted); font-size:12px; line-height:1.65; }
.auth-hint .mono { color:var(--text); font-size:11px; }
.auth-foot { margin-top:18px; color:var(--muted); text-align:center; font-size:11px; }
.auth-card .alert { margin-bottom:16px; }
.auth-card .field { margin-bottom:6px; }
.auth-card input[type=text], .auth-card input[type=password] { width:100%; }
@media (max-width:520px) {
  body.auth-page { padding:14px; }
  .auth-card { padding:22px 18px; border-radius:20px; }
}

/* ——— 1.0.35 UI refresh：更克制的表面、更清晰的主次层级 ——— */
:root {
  --bg:#f2f5f1;
  --surface:#f9fbf8;
  --surface-strong:#ffffff;
  --sidebar:#f7faf6;
  --sidebar-soft:#eaf0ea;
  --text:#19231d;
  --muted:#708076;
  --line:#dfe7dd;
  --line-strong:#cbd7cd;
  --brand:#3b624b;
  --brand-strong:#294d38;
  --brand-soft:#e7f0e9;
  --brand-ink:#f8fbf9;
  --field:#f5f8f4;
  --row-hover:#f2f7f2;
  --shadow:0 24px 60px rgba(27,45,34,.08);
  --shadow-soft:0 2px 3px rgba(27,45,34,.03),0 14px 36px rgba(27,45,34,.055);
}
:root[data-theme="dark"] {
  --surface-strong:#1d271f;
  --sidebar:#141b16;
  --line:#2d3a31;
  --shadow-soft:0 2px 3px rgba(0,0,0,.18),0 16px 36px rgba(0,0,0,.22);
}
body { letter-spacing:-.004em; }
.content { max-width:1440px; padding:27px 28px 48px; }
.page-head {
  align-items:center;
  margin-bottom:21px;
  padding-bottom:17px;
  border-bottom:1px solid color-mix(in oklab,var(--line) 78%,transparent);
}
.page-head h1 { font-size:34px; letter-spacing:-.052em; }
.page-head p { display:none; }
.page-head .actions { flex:0 0 auto; }
.eyebrow { margin-bottom:8px; font-size:10px; letter-spacing:.16em; }
.card {
  padding:20px;
  border-radius:18px;
  border-color:color-mix(in oklab,var(--line) 86%,transparent);
  background:var(--surface-strong);
  box-shadow:var(--shadow-soft);
}
.card h2, .card h3 { letter-spacing:-.03em; }
.section { margin-top:22px; }
.section-title { margin-bottom:14px; }
.section-title h2 { display:flex; align-items:center; gap:9px; font-size:18px; }
.section-title h2::before {
  content:"";
  width:3px;
  height:17px;
  flex:0 0 3px;
  border-radius:99px;
  background:linear-gradient(180deg,var(--brand),color-mix(in oklab,var(--brand) 38%,transparent));
}
.stat-card { min-height:146px; }
.stat-value { font-size:34px; }
.stat-card:first-child { background:linear-gradient(140deg,#3f654e 0%,#294b37 100%); box-shadow:0 18px 36px rgba(38,66,48,.17); }
.btn {
  min-height:40px;
  padding:8px 15px;
  border-radius:11px;
  font-weight:600;
}
.btn:hover { transform:translateY(-1px); }
.btn.primary {
  background:linear-gradient(180deg,#456f56 0%,#345a43 100%);
  box-shadow:0 7px 16px color-mix(in oklab,var(--brand) 20%,transparent);
}
.btn.primary:hover {
  background:linear-gradient(180deg,#4c7a5d 0%,#2d513c 100%);
  box-shadow:0 10px 22px color-mix(in oklab,var(--brand) 24%,transparent);
}
.btn.small { min-height:32px; padding:5px 10px; border-radius:9px; }
label.field { margin-bottom:6px; font-size:12px; }
input[type=text], input[type=password], input[type=number], input[type=url], input[type=search], textarea, select {
  border-radius:11px;
  background:var(--surface-strong);
}
input:focus, textarea:focus, select:focus { box-shadow:0 0 0 3px color-mix(in oklab,var(--brand) 11%,transparent); }
table { border-collapse:separate; border-spacing:0; }
th {
  padding:11px 12px;
  border-bottom:1px solid color-mix(in oklab,var(--line) 88%,transparent);
  background:color-mix(in oklab,var(--field) 74%,transparent);
  color:color-mix(in oklab,var(--muted) 92%,var(--text));
  font-size:10px;
  letter-spacing:.09em;
}
th:first-child { border-radius:9px 0 0 9px; }
th:last-child { border-radius:0 9px 9px 0; }
td { padding:12px; }
.badge { padding:3px 8px; border-radius:8px; font-size:10.5px; }
.chip { padding:6px 11px; border-radius:9px; background:var(--surface-strong); font-size:12px; }
.chip.active { background:var(--brand-soft); }
.tabs {
  width:max-content;
  max-width:100%;
  gap:4px;
  padding:4px;
  overflow:auto;
  border:1px solid color-mix(in oklab,var(--line) 82%,transparent);
  border-radius:12px;
  background:var(--field);
  scrollbar-width:none;
}
.tabs::-webkit-scrollbar { display:none; }
.tab { padding:7px 12px; border:0; border-radius:9px; white-space:nowrap; }
.tab.active {
  border:0;
  background:var(--surface-strong);
  color:var(--brand-strong);
  box-shadow:0 2px 7px color-mix(in oklab,var(--shadow-soft) 75%,transparent);
}
.tab span { border-radius:7px; }
details.batch { border-radius:16px; }
details.batch summary:hover { background:color-mix(in oklab,var(--field) 56%,transparent); }
.empty { padding:44px 16px; }
.empty-icon {
  width:58px;
  height:58px;
  border:1px solid color-mix(in oklab,var(--brand) 12%,var(--line));
  background:linear-gradient(145deg,var(--brand-soft),var(--field));
  box-shadow:0 8px 20px color-mix(in oklab,var(--brand) 9%,transparent);
}
.settings-nav {
  border-radius:16px;
  background:var(--surface-strong);
  box-shadow:var(--shadow-soft);
}
.settings-nav button, .settings-nav .settings-nav-link { border-radius:10px; }
.settings-nav button[aria-selected="true"], .settings-nav .settings-nav-link[aria-selected="true"] {
  box-shadow:inset 3px 0 0 var(--brand);
}
.settings-savebar {
  position:sticky;
  bottom:10px;
  z-index:25;
  border-radius:13px;
  background:color-mix(in oklab,var(--surface-strong) 88%,transparent);
  backdrop-filter:blur(16px) saturate(115%);
  box-shadow:0 12px 30px color-mix(in oklab,var(--shadow-soft) 82%,transparent);
}

/* 搜索页：输入框固定占比，窄屏下自动换行，避免被下拉框挤成一个小圆点 */
.search-card { padding:20px 22px 22px; }
.search-form {
  display:grid;
  grid-template-columns:minmax(0,1fr) 156px 156px auto;
  align-items:center;
  gap:10px;
  margin:0 0 12px;
}
.search-input-wrap { position:relative; display:block; min-width:0; margin:0; }
.search-input-wrap svg {
  position:absolute;
  left:14px;
  top:50%;
  width:18px;
  height:18px;
  transform:translateY(-50%);
  color:var(--muted);
  pointer-events:none;
}
.search-input-wrap input[type="search"] {
  width:100%;
  min-height:48px;
  padding:11px 14px 11px 42px;
  border-radius:13px;
  background:var(--field);
  font-size:15px;
}
.search-form select { width:100%; min-height:48px; border-radius:13px; background:var(--field); }
.search-form .btn { min-height:48px; padding:0 22px; border-radius:13px; }
.search-scope { display:flex; flex-wrap:wrap; align-items:center; gap:8px; margin:0 0 18px; }
.search-loading { color:var(--muted); font-size:11.5px; white-space:nowrap; }
.search-results .section-title { margin-top:20px; }
.search-results .section-title:first-of-type { margin-top:0; }

@media (max-width:1180px) {
  .grid.cols-4, .grid.cols-3 { grid-template-columns:repeat(2,minmax(0,1fr)); }
}
@media (max-width:980px) {
  .page-head { align-items:flex-start; }
  .page-head .actions { justify-content:flex-start; }
  .search-form { grid-template-columns:minmax(0,1fr) minmax(0,1fr) auto; }
  .search-input-wrap { grid-column:1 / -1; }
  .search-form select, .search-form .btn { min-height:44px; }
  .search-input-wrap input[type="search"] { min-height:46px; }
}
@media (max-width:640px) {
  .content { padding:20px 16px 40px; }
  .page-head { padding-bottom:14px; margin-bottom:18px; }
  .page-head h1 { font-size:27px; }
  .page-head .actions { width:100%; }
  .page-head .actions .btn { flex:1 1 auto; }
  .card { padding:17px; border-radius:16px; }
  .stat-card { min-height:132px; }
  .stat-value { font-size:30px; }
  .btn { min-height:38px; }
}
@media (max-width:520px) {
  .search-form { grid-template-columns:1fr 1fr; }
  .search-form .btn { grid-column:1 / -1; width:100%; }
  .grid.cols-4, .grid.cols-3 { grid-template-columns:1fr; }
}
/* ——— 1.0.36：设置单列、去除说明小字、任务表错误列与固定操作列 ——— */
.settings-stack { display:grid; grid-template-columns:minmax(0,1fr); gap:16px; }
.settings-panel { padding-bottom:76px; }
.sub,
.settings-panel-head p,
.settings-nav-hint,
.settings-note,
.settings-savebar > .muted,
.settings-group-title .muted,
.form-grid .muted.small,
.empty-hint,
p.muted.small { display:none !important; }

.task-table-wrap { width:100%; overflow-x:auto; }
.table-scroll .task-table { width:100%; min-width:1040px; table-layout:fixed; }
.task-table th, .task-table td { overflow:hidden; }
.task-table .check { width:36px; }
.task-table .task-title-col { width:24%; }
.task-table .task-source-col { width:11%; }
.task-table .task-progress-col { width:13%; }
.task-table .task-status-col { width:8%; }
.task-table .task-error-col { width:19%; }
.task-table .task-path-col { width:17%; }
.task-table .task-actions-col { width:116px; }
.task-table .task-title-cell strong,
.task-table .task-title-cell .muted.small,
.task-table .task-source-cell .small,
.task-table .task-source-cell .muted.small {
  display:block;
  overflow:hidden;
  text-overflow:ellipsis;
  white-space:nowrap;
}
.task-table .task-path-cell .truncate {
  display:block;
  width:100%;
  max-width:100%;
  overflow:hidden;
  text-overflow:ellipsis;
  white-space:nowrap;
}
.task-table .task-error-cell { color:var(--bad); font-size:12px; line-height:1.45; }
.task-table .task-error {
  display:-webkit-box;
  max-width:100%;
  overflow:hidden;
  overflow-wrap:anywhere;
  -webkit-box-orient:vertical;
  -webkit-line-clamp:3;
}
.task-table th.task-actions-col,
.task-table td.task-actions-cell {
  position:sticky;
  right:0;
  z-index:3;
  background:var(--surface-strong);
  box-shadow:-12px 0 18px -14px rgba(15,28,20,.32);
}
.task-table th.task-actions-col {
  z-index:4;
  background:color-mix(in oklab,var(--field) 74%,var(--surface-strong));
}
.task-table tbody tr:hover td.task-actions-cell { background:var(--row-hover); }
.task-table td.task-actions-cell .btn { white-space:nowrap; }

@media (prefers-reduced-motion:reduce) {
  *, *::before, *::after { scroll-behavior:auto !important; animation-duration:.01ms !important; transition-duration:.01ms !important; }
  /* 加载动画承担“操作已收到”的反馈，降速而不是完全静止 */
  .route-progress::before, .btn.is-busy::after, .icon-btn.is-busy::after { animation-duration:1.8s !important; }
}
"##;

/// 登录 / 初始化页面使用独立外壳，不渲染侧边栏和播放器，避免未登录时
/// 页面脚本继续请求受保护接口。
pub fn auth_page(title: &str, body: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>{title} · Flux Music</title>
<script>{THEME_INIT}</script>
<script>if (window.self !== window.top) document.documentElement.classList.add('embedded');</script>
<style>{STYLE}</style>
</head>
<body class="auth-page">
<div class="auth-shell">
  <div class="auth-card">
    {body}
  </div>
  <div class="auth-foot">Flux Music · 本地音乐工作台</div>
</div>
<script>{LOADING_SCRIPT}</script>
</body>
</html>"#,
        title = esc(title),
        body = body,
    )
}

/// Invitation to install a newer GitHub release, rendered above every page.
pub fn update_banner(state: &AppState) -> String {
    let status = state.updates.status();
    if !status.has_update() {
        return String::new();
    }
    let latest = status.latest.as_deref().unwrap_or("新版本");
    let action = if status.stage == crate::update::UpdateStage::Available {
        r#"<form method="post" action="/settings/update/install" style="margin:0"><button class="btn primary" type="submit">立即更新</button></form>"#.to_string()
    } else {
        format!(
            r#"<span class="muted small">{}</span>"#,
            esc(&status.message)
        )
    };
    format!(
        r#"<div class="alert success" style="display:flex;gap:12px;align-items:center;flex-wrap:wrap;margin-bottom:16px">
  <span style="flex:1;min-width:200px"><strong>发现新版本 v{latest}</strong> <span class="muted small">当前 v{current}</span></span>
  {action}
  <a class="btn" href="/settings#update">更新设置</a>
</div>"#,
        latest = esc(latest),
        current = esc(&status.current),
        action = action
    )
}

pub fn shell(
    state: &AppState,
    stats: &TaskStats,
    today_completed: u64,
    title: &str,
    active: &str,
    body: &str,
) -> String {
    let nav = [
        ("/", "首页", "home", "媒体库"),
        ("/search", "搜索", "search", ""),
        ("/tasks", "下载任务", "download", ""),
        ("/playlists", "歌单管理", "playlist", "管理"),
        ("/schedule", "定时任务", "calendar", ""),
        ("/sources", "音源管理", "music", ""),
        ("/accounts", "账号管理", "user", ""),
        ("/settings", "系统设置", "settings", ""),
    ];
    let mut nav_html = String::new();
    for (href, label, icon, group) in nav {
        if !group.is_empty() {
            nav_html.push_str(&format!(r#"<p class="nav-label">{group}</p>"#));
        }
        nav_html.push_str(&format!(
            r#"<a class="nav-item{}" href="{}"><span class="nav-icon">{}</span><span>{}</span></a>"#,
            if href == active { " active" } else { "" },
            href,
            nav_icon(icon),
            label
        ));
    }

    let running = stats.downloading + stats.pending;
    let status = if running > 0 {
        format!(r#"<span class="dot busy"></span>运行中 · {running} 个任务"#)
    } else if stats.paused > 0 {
        format!(
            r#"<span class="dot warn"></span>已暂停 · {} 个任务"#,
            stats.paused
        )
    } else {
        r#"<span class="dot ok"></span>空闲"#.to_string()
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>{title} · Flux Music</title>
<script>{THEME_INIT}</script>
<script>if (window.self !== window.top) document.documentElement.classList.add('embedded');</script>
<script src="https://unpkg.com/htmx.org@2.0.4" defer></script>
<style>{STYLE}</style>
</head>
<body>
<div class="app-atmosphere">
<div class="layout">
  <aside class="sidebar" id="sidebar" aria-label="主导航">
    <button class="icon-btn sidebar-close" type="button" onclick="toggleNav(false)" aria-label="关闭菜单">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
    </button>
    <a class="logo" href="/">
      <span class="logo-mark">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/></svg>
      </span>
      <span class="logo-copy"><strong>Flux Music</strong><span>本地音乐工作台</span></span>
    </a>
    <nav class="nav">{nav_html}</nav>
    <div class="sidebar-foot">
      <button class="sidebar-help" type="button" onclick="openOnboarding(true)">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M9.5 9a2.5 2.5 0 1 1 4 2c-.9.7-1.5 1.2-1.5 2.4"/><path d="M12 17h.01"/></svg>
        <span>使用指引</span>
      </button>
      <div class="foot-line"><strong>Flux Music</strong><span class="foot-badge">v{version}</span></div>
      <div class="foot-line"><span class="dot ok"></span><span>本地音乐库在线</span></div>
    </div>
  </aside>
  <div class="nav-backdrop" onclick="toggleNav(false)"></div>
  <div class="main">
    <header class="topbar">
      <div class="topbar-left">
        <button class="icon-btn mobile-menu" type="button" onclick="toggleNav(true)" aria-label="打开菜单">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M4 6h16"/><path d="M4 12h16"/><path d="M4 18h16"/></svg>
        </button>
        <div class="status-pill"><span class="status">{status}</span></div>
      </div>
      <div class="right">
        <span class="top-stat hide-sm"><em>今日完成</em><strong>{today_completed}</strong></span>
        <span class="top-stat hide-sm"><em>累计</em><strong>{completed}</strong></span>
        <span class="top-stat hide-sm"><em>运行</em><strong>{uptime}</strong></span>
        <button class="icon-btn theme-toggle" id="theme-toggle" type="button" onclick="toggleTheme()" aria-label="切换明暗主题">
          <svg class="sun" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>
          <svg class="moon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>
        </button>
        <form method="post" action="/logout" class="inline-form" style="margin:0"><button class="icon-btn" type="submit" title="退出登录" aria-label="退出登录"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><path d="m16 17 5-5-5-5"/><path d="M21 12H9"/></svg></button></form>
      </div>
    </header>
    <main class="content">
      {update_banner}
      {body}
    </main>
  </div>
</div>
</div>
<div id="sync-progress" class="sync-progress" hidden aria-live="polite"></div>
<div id="onboarding" class="onboarding" role="dialog" aria-modal="true" aria-labelledby="onboarding-title" aria-hidden="true">
  <div class="onboarding-backdrop" onclick="closeOnboarding()"></div>
  <div class="onboarding-panel">
    <button class="onboarding-skip" type="button" onclick="closeOnboarding()">跳过</button>
    <div class="onboarding-kicker" id="onboarding-kicker">快速开始 · 1/4</div>
    <h2 id="onboarding-title">先确认音乐库位置</h2>
    <p id="onboarding-copy">打开系统设置，确认音乐库目录和下载缓存目录。之后的下载、扫描和歌单都会以这里为基准。</p>
    <div class="onboarding-steps" id="onboarding-dots" aria-hidden="true"></div>
    <div class="onboarding-actions">
      <span class="onboarding-hint">随时可从侧栏“使用指引”重新打开</span>
      <button class="btn" type="button" onclick="closeOnboarding()">稍后再说</button>
      <a class="btn" id="onboarding-go" href="/settings" onclick="closeOnboarding()">去确认目录</a>
      <button class="btn primary" id="onboarding-next" type="button" onclick="onboardingNext()">下一步</button>
    </div>
  </div>
</div>
<div id="audio-player" class="audio-player" hidden aria-label="音乐播放器">
  <audio id="audio-player-audio" preload="metadata"></audio>
  <div id="player-cover" class="player-cover">♪</div>
  <div class="player-meta"><strong id="player-title">未播放</strong><span id="player-artist" class="muted small">选择歌曲开始播放</span></div>
  <div class="player-controls">
    <button class="icon-btn" id="player-prev" type="button" aria-label="上一首">‹</button>
    <button class="player-toggle" id="player-toggle" type="button" aria-label="播放">▶</button>
    <button class="icon-btn" id="player-next" type="button" aria-label="下一首">›</button>
  </div>
  <div class="player-timeline">
    <span id="player-current">0:00</span>
    <input id="player-seek" type="range" min="0" max="1000" value="0" step="1" aria-label="播放进度">
    <span id="player-duration">0:00</span>
  </div>
  <div class="player-volume">
    <span aria-hidden="true">音量</span>
    <input id="player-volume" type="range" min="0" max="100" value="80" aria-label="音量">
  </div>
  <button class="icon-btn player-close" id="player-close" type="button" aria-label="关闭播放器">×</button>
</div>
<script>{APP_SCRIPT}</script>
<script>{PLAYER_SCRIPT}</script>
<script>{LOADING_SCRIPT}</script>
<script>{PJAX_SCRIPT}</script>
<script>{PROGRESS_SCRIPT}</script>
</body>
</html>"#,
        title = esc(title),
        version = crate::app::APP_VERSION,
        update_banner = update_banner(state),
        completed = stats.completed,
        uptime = esc(&state.uptime_display()),
    )
}
