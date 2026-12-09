//! Account and QR login management.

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
    accounts::{OfficialLoginMethod, OfficialLoginState},
    app::AppState,
    core::{AccountProfile, MusicAccount, MusicPlatform, QrLoginState},
    ui::{home::today_completed, render},
};

path_param!(account_id);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct AccountsQuery {
    pub msg: Option<String>,
    pub err: Option<String>,
}

fn vip_badge(account: &MusicAccount) -> String {
    match account.vip_level {
        crate::core::VipLevel::None => r#"<span class="badge muted">普通用户</span>"#.to_string(),
        crate::core::VipLevel::Vip => format!(
            r#"<span class="badge busy">{}</span>"#,
            render::esc(&account.display_vip())
        ),
        crate::core::VipLevel::Svip => format!(
            r#"<span class="badge warn">{}</span>"#,
            render::esc(&account.display_vip())
        ),
    }
}

fn avatar(account: &MusicAccount) -> String {
    let initial = account
        .account_name
        .chars()
        .next()
        .map(|ch| ch.to_string())
        .unwrap_or_else(|| "♪".to_string());
    match &account.avatar_url {
        Some(url) if !url.trim().is_empty() => format!(
            r#"<img src="{}" alt="" referrerpolicy="no-referrer" style="width:38px;height:38px;border-radius:12px;object-fit:cover;background:var(--brand-soft)">"#,
            render::attr(url)
        ),
        _ => format!(
            r#"<span style="display:grid;place-items:center;width:38px;height:38px;border-radius:12px;background:var(--brand-soft);color:var(--brand-strong);font-weight:650">{}</span>"#,
            render::esc(&initial)
        ),
    }
}

fn selection_panel(platform: MusicPlatform, accounts: &[MusicAccount]) -> String {
    let usable = accounts
        .iter()
        .filter(|account| account.platform == platform && account.usable())
        .collect::<Vec<_>>();
    if usable.is_empty() {
        return format!(
            r#"<div class="selection-box">
  <div class="selection-title"><strong>{}</strong><span class="badge muted">未登录</span></div>
  <p class="muted small">添加该平台账号后，可在这里直接选择当前登录账号。</p>
</div>"#,
            platform.label()
        );
    }
    let selected_id = usable
        .iter()
        .find(|account| account.is_selected)
        .map(|account| account.id.to_string())
        .unwrap_or_default();
    let options = usable
        .iter()
        .map(|account| {
            let selected = account.id.to_string() == selected_id;
            format!(
                r#"<option value="{}"{}>{} · {}</option>"#,
                account.id,
                if selected { " selected" } else { "" },
                render::esc(&account.account_name),
                render::esc(&account.display_vip())
            )
        })
        .collect::<String>();
    format!(
        r#"<div class="selection-box">
  <div class="selection-title"><strong>{}</strong><span class="badge ok">已登录 {count} 个</span></div>
  <form method="post" action="/accounts/select" class="selection-form">
    <select name="account_id" onchange="this.form.submit()" aria-label="选择 {} 登录账号">{options}</select>
    <noscript><button class="btn small">切换</button></noscript>
  </form>
  <p class="muted small">下拉选择后立即生效，下载与歌单读取都会使用这个账号。</p>
</div>"#,
        platform.label(),
        platform.label(),
        count = usable.len()
    )
}

#[route(GET "/accounts")]
pub async fn page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<AccountsQuery>(cx)?;
    let stats = state.engine.stats().await.unwrap_or_default();
    let today = today_completed(&state).await;
    let accounts = state.accounts.list().await.unwrap_or_default();

    let rows = if accounts.is_empty() {
        render::empty_state(
            "还没有配置账号",
            "可直接用 QQ 音乐 / 网易云扫码，或打开官方窗口完成微信登录；也可以手动粘贴 Cookie。",
        )
    } else {
        let mut html = String::from(
            r#"<table><thead><tr><th>平台 / 账号</th><th>会员</th><th>Cookie</th><th>使用</th><th>状态</th><th>操作</th></tr></thead><tbody>"#,
        );
        for account in &accounts {
            html.push_str(&format!(
                r#"<tr>
<td><div class="account-cell">{avatar}<div><strong>{name}</strong>{current}<div class="muted small">{platform} · 添加于 {created}</div></div></div></td>
<td>{vip}</td>
<td class="mono small">{hint}…</td>
<td class="small">{requests} 次<div class="muted small">最近 {last_used}</div></td>
<td>{active}</td>
<td><div class="actions">
<form method="post" action="/accounts/{id}/active" class="inline-form"><input type="hidden" name="active" value="{next_active}"><button class="btn small">{toggle}</button></form>
<form method="post" action="/accounts/{id}/delete" class="inline-form" onsubmit="return confirm('删除该账号？')"><button class="btn small danger">删除</button></form>
</div></td>
</tr>"#,
                avatar = avatar(account),
                name = render::esc(&account.account_name),
                current = if account.is_selected {
                    r#" <span class="badge ok">当前登录</span>"#
                } else {
                    ""
                },
                platform = account.platform.label(),
                created = account.created_at.format("%Y-%m-%d"),
                vip = vip_badge(account),
                hint = render::esc(&account.cookie_hint),
                requests = account.request_count,
                last_used = account
                    .last_used_at
                    .map(|time| time.format("%m-%d %H:%M").to_string())
                    .unwrap_or_else(|| "未使用".to_string()),
                id = account.id,
                active = if account.usable() {
                    r#"<span class="badge ok">可用</span>"#
                } else if account.is_active {
                    r#"<span class="badge bad">已过期</span>"#
                } else {
                    r#"<span class="badge muted">已停用</span>"#
                },
                next_active = if account.is_active { "false" } else { "true" },
                toggle = if account.is_active { "停用" } else { "启用" },
            ));
        }
        html.push_str("</tbody></table>");
        format!(r#"<div class="table-scroll">{html}</div>"#)
    };

    let selections = MusicPlatform::account_platforms()
        .into_iter()
        .map(|platform| selection_panel(platform, &accounts))
        .collect::<String>();

    let body = format!(
        r#"<div class="page-head">
  <div><span class="eyebrow"><span class="eyebrow-dot"></span>账号与凭据</span><h1>账号管理</h1></div>
</div>
{flash}
<div class="card section">
  <div class="section-title"><h2>当前登录账号</h2><span class="muted small">按平台选择</span></div>
  <div class="grid cols-2">{selections}</div>
</div>
<div class="card section">
  <div class="section-title"><h2>账号池</h2><span class="muted small">{count} 个账号</span></div>
  {rows}
</div>
<div class="grid cols-2 section">
  <div class="card">
    <h2>添加账号</h2>
    <p class="sub">从浏览器开发者工具复制 <span class="mono">Cookie</span> 请求头完整内容。保存时会自动读取昵称、头像和会员等级。</p>
    <form method="post" action="/accounts/add">
      <div class="form-grid">
        <div><label class="field">平台</label><select name="platform">{platforms}</select></div>
        <div><label class="field">账号备注（可选）</label><input type="text" name="account_name" placeholder="留空则使用平台昵称"></div>
        <div class="full"><label class="field">Cookie</label><textarea name="cookie" required placeholder="MUSIC_U=...; __csrf=..."></textarea></div>
      </div>
      <div class="actions" style="margin-top:14px"><button class="btn primary">识别并保存</button></div>
    </form>
  </div>
  <div class="card">
    <h2>快捷登录</h2>
    <p class="sub">QQ 音乐、网易云和微信都在页面内扫码，不再启动本机浏览器。</p>
    <div class="actions" style="flex-wrap:wrap;margin-bottom:12px">
      <form hx-post="/accounts/qr/create" hx-target='#qr-panel' hx-swap="innerHTML">
        <input type="hidden" name="platform" value="qqmusic">
        <button class="btn primary">QQ 音乐扫码</button>
      </form>
      <form hx-post="/accounts/qr/create" hx-target='#qr-panel' hx-swap="innerHTML">
        <input type="hidden" name="platform" value="netease">
        <button class="btn">网易云扫码</button>
      </form>
      <form hx-post="/accounts/qr/create" hx-target='#qr-panel' hx-swap="innerHTML">
        <input type="hidden" name="platform" value="wechat">
        <button class="btn">微信扫码</button>
      </form>
    </div>
    <div id="qr-panel"></div>
    <p class="muted small" style="margin-top:14px">微信扫码会直接显示微信官方二维码，扫码确认后自动读取 QQ 音乐 Cookie 并保存账号。</p>
    <p class="muted small" style="margin-top:8px">QQ 音乐网页端目前只提供 QQ / 微信登录，没有公开的手机号短信登录接口；手机号登录需要 QQ 音乐开放平台 SDK 资质，当前版本不提供。</p>
  </div>
</div>"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        count = accounts.len(),
        rows = rows,
        selections = selections,
        platforms = MusicPlatform::account_platforms()
            .into_iter()
            .map(|platform| format!(
                r#"<option value="{}">{}</option>"#,
                platform.key(),
                platform.label()
            ))
            .collect::<String>(),
    );

    Ok(Html(render::shell(
        &state,
        &stats,
        today,
        "账号管理",
        "/accounts",
        &body,
    )))
}

#[derive(Debug, Deserialize)]
pub struct AccountForm {
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub account_name: String,
    #[serde(default)]
    pub cookie: String,
}

fn redirect_error(error: impl std::fmt::Display) -> SeeOther {
    see_other(format!(
        "/accounts?err={}",
        crate::providers::encode_query(&error.to_string())
    ))
}

#[route(POST "/accounts/add")]
pub async fn add(cx: &Cx, Form(form): Form<AccountForm>) -> Result<SeeOther> {
    let state = app(cx);
    let platform = match MusicPlatform::from_str(form.platform.trim()) {
        Ok(platform) => platform,
        Err(error) => return Ok(redirect_error(error)),
    };
    if form.cookie.trim().is_empty() {
        return Ok(redirect_error("Cookie 不能为空"));
    }
    let profile = match state
        .providers
        .profile_for_cookie(platform, form.cookie.trim())
        .await
    {
        Ok(profile) => profile,
        Err(error) => {
            return Ok(redirect_error(format!(
                "读取 {} 账号资料失败：{}",
                platform.label(),
                error.user_message()
            )))
        }
    };
    match state
        .accounts
        .add(platform, &form.account_name, &form.cookie, &profile)
        .await
    {
        Ok(account) => Ok(see_other(format!(
            "/accounts?msg={}",
            crate::providers::encode_query(&format!(
                "账号 {} 已保存 · {}",
                account.account_name,
                account.display_vip()
            ))
        ))),
        Err(error) => Ok(redirect_error(error)),
    }
}

#[derive(Debug, Deserialize)]
pub struct ActiveForm {
    #[serde(default)]
    pub active: bool,
}

#[route(POST "/accounts/{account_id}/active")]
pub async fn set_active(cx: &Cx, Form(form): Form<ActiveForm>) -> Result<SeeOther> {
    let state = app(cx);
    let id = account_id(cx).to_string();
    match state.accounts.set_active(&id, form.active).await {
        Ok(()) => Ok(see_other("/accounts?msg=账号状态已更新")),
        Err(error) => Ok(redirect_error(error)),
    }
}

#[derive(Debug, Deserialize)]
pub struct SelectForm {
    #[serde(default)]
    pub account_id: String,
}

#[route(POST "/accounts/select")]
pub async fn select(cx: &Cx, Form(form): Form<SelectForm>) -> Result<SeeOther> {
    let state = app(cx);
    if form.account_id.trim().is_empty() {
        return Ok(redirect_error("请选择账号"));
    }
    match state.accounts.select(form.account_id.trim()).await {
        Ok(true) => Ok(see_other("/accounts?msg=当前登录账号已切换")),
        Ok(false) => Ok(see_other("/accounts?err=账号不存在")),
        Err(error) => Ok(redirect_error(error)),
    }
}

#[route(POST "/accounts/{account_id}/delete")]
pub async fn delete(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let id = account_id(cx).to_string();
    match state.accounts.delete(&id).await {
        Ok(true) => Ok(see_other("/accounts?msg=账号已删除")),
        Ok(false) => Ok(see_other("/accounts?err=账号不存在")),
        Err(error) => Ok(redirect_error(error)),
    }
}

#[derive(Debug, Deserialize)]
pub struct QrCreateForm {
    #[serde(default)]
    pub platform: String,
}

#[route(POST "/accounts/qr/create")]
pub async fn qr_create(cx: &Cx, Form(form): Form<QrCreateForm>) -> Result<Html<String>> {
    let state = app(cx);
    let is_wechat = form.platform.trim().eq_ignore_ascii_case("wechat");
    let platform = if is_wechat {
        MusicPlatform::QQMusic
    } else {
        MusicPlatform::from_str(form.platform.trim()).unwrap_or(MusicPlatform::Netease)
    };
    if !is_wechat && !matches!(platform, MusicPlatform::Netease | MusicPlatform::QQMusic) {
        return Ok(Html(
            r#"<div class="alert error">该平台暂不支持扫码登录，请手动粘贴 Cookie。</div>"#
                .to_string(),
        ));
    }
    let session = if is_wechat {
        state.qr.create_wechat().await
    } else {
        state.qr.create(platform).await
    };
    match session {
        Ok(session) => {
            let poll_url = format!(
                "/accounts/qr/poll?key={}",
                crate::providers::encode_query(&session.key)
            );
            let qr_image = session.image_data_url.clone().unwrap_or_else(|| {
                format!(
                    "https://api.qrserver.com/v1/create-qr-code/?size=180x180&data={}",
                    crate::providers::encode_query(&session.url)
                )
            });
            let (title, hint, alt) = if is_wechat {
                (
                    "使用微信扫一扫",
                    "二维码约 2 分钟内有效。扫码后请在手机上确认登录。",
                    "微信登录二维码",
                )
            } else {
                match platform {
                    MusicPlatform::QQMusic => (
                        "使用 QQ 手机版扫码",
                        "二维码约 2 分钟内有效。扫码后请在手机上确认登录。",
                        "QQ 音乐登录二维码",
                    ),
                    _ => (
                        "使用网易云音乐 App 扫码",
                        "二维码约 5 分钟内有效。也可复制链接在手机打开。",
                        "网易云登录二维码",
                    ),
                }
            };
            let link = if session.url.is_empty() {
                String::new()
            } else {
                format!(
                    r#"<div class="qr-url mono">{}</div>"#,
                    render::esc(&session.url)
                )
            };
            Ok(Html(format!(
                r#"<div class="qr-box">
  <img src="{}" alt="{}" width="160" height="160" style="border-radius:10px;background:#fff;padding:6px">
  <div style="flex:1;min-width:0">
    <div style="font-weight:600">{}</div>
    <p class="muted small" style="margin:4px 0 8px">{}</p>
    {}
    <div id="qr-status" hx-get="{}" hx-trigger="load, every 2s" hx-swap="outerHTML" style="margin-top:10px"><span class="badge busy">等待扫码…</span></div>
  </div>
</div>"#,
                render::attr(&qr_image),
                render::esc(alt),
                render::esc(title),
                render::esc(hint),
                link,
                render::attr(&poll_url)
            )))
        }
        Err(error) => Ok(Html(format!(
            r#"<div class="alert error">创建二维码失败：{}</div>"#,
            render::esc(&error.user_message())
        ))),
    }
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct QrPollQuery {
    pub key: Option<String>,
}

#[route(GET "/accounts/qr/poll")]
pub async fn qr_poll(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<QrPollQuery>(cx)?;
    let key = match query.key.as_deref().filter(|key| !key.is_empty()) {
        Some(key) => key.to_string(),
        None => {
            return Ok(Html(
                r#"<span class="badge bad">缺少二维码 key</span>"#.to_string(),
            ))
        }
    };
    let poll_url = format!(
        "/accounts/qr/poll?key={}",
        crate::providers::encode_query(&key)
    );
    let platform = state
        .qr
        .get(&key)
        .map(|session| session.platform)
        .unwrap_or(MusicPlatform::Netease);
    let platform_key = state.qr.platform_key(&key).unwrap_or("netease");
    match state.qr.poll(&key).await {
        Ok(QrLoginState::Waiting) => Ok(Html(format!(
            r#"<div id="qr-status" hx-get="{}" hx-trigger="every 2s" hx-swap="outerHTML"><span class="badge busy">等待扫码…</span></div>"#,
            render::attr(&poll_url)
        ))),
        Ok(QrLoginState::Scanned) => Ok(Html(format!(
            r#"<div id="qr-status" hx-get="{}" hx-trigger="every 2s" hx-swap="outerHTML"><span class="badge warn">已扫码，请在手机上确认</span></div>"#,
            render::attr(&poll_url)
        ))),
        Ok(QrLoginState::Expired) => Ok(Html(format!(
            r##"<div id="qr-status"><span class="badge bad">二维码已过期</span> <form hx-post="/accounts/qr/create" hx-target="#qr-panel" hx-swap="innerHTML" style="display:inline"><input type="hidden" name="platform" value="{}"><button class="btn small">重新生成</button></form></div>"##,
            render::esc(platform_key)
        ))),
        Ok(QrLoginState::Confirmed { cookie, nickname }) => {
            let profile = match state.providers.profile_for_cookie(platform, &cookie).await {
                Ok(profile) => profile,
                Err(_) => AccountProfile::new(platform, nickname.clone()),
            };
            match state.accounts.add(platform, "", &cookie, &profile).await {
                Ok(account) => Ok(Html(format!(
                    r#"<div id="qr-status"><span class="badge ok">登录成功</span> <span class="small">账号 {} 已保存 · {}</span></div>"#,
                    render::esc(&account.account_name),
                    render::esc(&account.display_vip())
                ))),
                Err(error) => Ok(Html(format!(
                    r#"<div id="qr-status"><span class="badge bad">保存失败</span> <span class="small">{}</span></div>"#,
                    render::esc(&error.user_message())
                ))),
            }
        }
        Err(error) => Ok(Html(format!(
            r#"<div id="qr-status"><span class="badge bad">{}</span></div>"#,
            render::esc(&error.user_message())
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub struct OfficialStartForm {
    #[serde(default)]
    pub method: String,
}

#[route(POST "/accounts/official/start")]
pub async fn official_start(cx: &Cx, Form(form): Form<OfficialStartForm>) -> Result<Html<String>> {
    let state = app(cx);
    let method = match OfficialLoginMethod::parse(&form.method) {
        Ok(method) => method,
        Err(error) => {
            return Ok(Html(format!(
                r#"<div class="alert error">{}</div>"#,
                render::esc(&error.user_message())
            )))
        }
    };
    match state.official_login.start(method) {
        Ok(session) => {
            let poll_url = format!(
                "/accounts/official/poll?key={}",
                crate::providers::encode_query(&session.key)
            );
            let hint = match method {
                OfficialLoginMethod::Wechat => {
                    "已打开官方微信扫码窗口，请使用微信扫一扫并确认登录。"
                }
                OfficialLoginMethod::Phone => {
                    "已打开 QQ 音乐官方登录页，请选择手机号登录并完成短信验证。"
                }
            };
            Ok(Html(format!(
                r#"<div class="qr-box">
  <div style="display:grid;place-items:center;width:56px;height:56px;border-radius:16px;background:var(--brand-soft);font-size:26px">↗</div>
  <div style="flex:1;min-width:0">
    <div style="font-weight:600">{}登录窗口已打开</div>
    <p class="muted small" style="margin:4px 0 8px">{}</p>
    <p class="muted small" style="margin:0 0 8px">请在弹出的独立浏览器窗口完成操作，不要关闭窗口；登录成功后这里会自动保存账号并关闭窗口。</p>
    <div id="official-status" hx-get="{}" hx-trigger="load, every 2s" hx-swap="outerHTML"><span class="badge busy">等待官方登录完成…</span></div>
  </div>
</div>"#,
                render::esc(method.label()),
                render::esc(hint),
                render::attr(&poll_url)
            )))
        }
        Err(error) => Ok(Html(format!(
            r#"<div class="alert error">无法打开官方登录窗口：{}</div>"#,
            render::esc(&error.user_message())
        ))),
    }
}

#[route(GET "/accounts/official/poll")]
pub async fn official_poll(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let query = query_params::<QrPollQuery>(cx)?;
    let key = match query.key.as_deref().filter(|key| !key.is_empty()) {
        Some(key) => key.to_string(),
        None => {
            return Ok(Html(
                r#"<span class="badge bad">缺少官方登录会话</span>"#.to_string(),
            ))
        }
    };
    let poll_url = format!(
        "/accounts/official/poll?key={}",
        crate::providers::encode_query(&key)
    );
    let method = state
        .official_login
        .method(&key)
        .unwrap_or(OfficialLoginMethod::Wechat);
    match state.official_login.poll(&key).await {
        Ok(OfficialLoginState::Waiting) => Ok(Html(format!(
            r#"<div id="official-status" hx-get="{}" hx-trigger="every 2s" hx-swap="outerHTML"><span class="badge busy">等待官方登录完成…</span></div>"#,
            render::attr(&poll_url)
        ))),
        Ok(OfficialLoginState::Confirmed { cookie }) => {
            let profile = match state
                .providers
                .profile_for_cookie(MusicPlatform::QQMusic, &cookie)
                .await
            {
                Ok(profile) => profile,
                Err(_) => AccountProfile::new(MusicPlatform::QQMusic, "QQ 音乐账号"),
            };
            match state
                .accounts
                .add(MusicPlatform::QQMusic, "", &cookie, &profile)
                .await
            {
                Ok(account) => {
                    state.official_login.consume(&key);
                    Ok(Html(format!(
                        r#"<div id="official-status"><span class="badge ok">登录成功</span> <span class="small">账号 {} 已保存 · {}</span></div>"#,
                        render::esc(&account.account_name),
                        render::esc(&account.display_vip())
                    )))
                }
                Err(error) => Ok(Html(format!(
                    r#"<div id="official-status"><span class="badge bad">保存失败</span> <span class="small">{}</span></div>"#,
                    render::esc(&error.user_message())
                ))),
            }
        }
        Ok(OfficialLoginState::Expired) => {
            let method_key = match method {
                OfficialLoginMethod::Wechat => "wechat",
                OfficialLoginMethod::Phone => "phone",
            };
            Ok(Html(format!(
                r##"<div id="official-status"><span class="badge bad">官方登录窗口已超时</span> <form hx-post="/accounts/official/start" hx-target="#qr-panel" hx-swap="innerHTML" style="display:inline"><input type="hidden" name="method" value="{}"><button class="btn small">重新打开</button></form></div>"##,
                method_key
            )))
        }
        Ok(OfficialLoginState::Failed(message)) => Ok(Html(format!(
            r#"<div id="official-status"><span class="badge bad">登录失败</span> <span class="small">{}</span></div>"#,
            render::esc(&message)
        ))),
        Err(error) => Ok(Html(format!(
            r#"<div id="official-status"><span class="badge bad">{}</span></div>"#,
            render::esc(&error.user_message())
        ))),
    }
}
