//! 登录、初始化账号、登出与全站鉴权层。

use std::sync::Arc;

use topcoat::{
    context::{context, Cx},
    cookie::{cookies, time::Duration as CookieDuration, Cookie, Cookies, SameSite},
    router::{
        content::{Form, Html},
        error::{see_other, unauthorized, SeeOther},
        query_params, request, route, Body, Layer, LayerFuture, Next, Path,
    },
    Result,
};

use crate::{
    app::AppState,
    auth::{AuthService, SESSION_COOKIE},
    config::{app_config::AuthConfig, loader::ConfigManager},
    ui::render,
};

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[query_params(error = bad_request)]
#[derive(Debug, Default)]
pub struct AuthQuery {
    pub next: Option<String>,
    pub msg: Option<String>,
    pub err: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct LoginForm {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub next: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct SetupForm {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub confirm: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct AuthSettingsForm {
    #[serde(default)]
    pub current_password: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub new_password: String,
    #[serde(default)]
    pub confirm_password: String,
}

fn safe_next(value: &str) -> String {
    let value = value.trim();
    if value.starts_with('/') && !value.starts_with("//") && !value.contains('\\') {
        value.to_string()
    } else {
        "/".to_string()
    }
}

fn query_next(cx: &Cx) -> String {
    request::uri(cx)
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string())
}

fn encode(value: &str) -> String {
    crate::providers::encode_query(value)
}

fn session_token(cx: &Cx) -> String {
    cookies(cx)
        .get(SESSION_COOKIE)
        .map(|cookie| cookie.value().to_string())
        .unwrap_or_default()
}

fn set_session_cookie(cx: &Cx, token: &str, config: &AuthConfig) {
    let mut cookie = Cookie::new(SESSION_COOKIE, token.to_string());
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Lax);
    cookie.set_max_age(CookieDuration::seconds(
        config.session_seconds().min(i64::MAX as u64) as i64,
    ));
    cookies(cx).add(cookie);
}

fn clear_session_cookie(cx: &Cx) {
    let mut cookie = Cookie::new(SESSION_COOKIE, "");
    cookie.set_path("/");
    cookies(cx).remove(cookie);
}

fn login_form(next: &str, username: &str) -> String {
    format!(
        r#"<form method="post" action="/login">
  <input type="hidden" name="next" value="{next}">
  <div class="field-row"><label class="field" for="login-username">账号</label>
    <input id="login-username" type="text" name="username" value="{username}" autocomplete="username" autofocus required>
  </div>
  <div class="field-row"><label class="field" for="login-password">密码</label>
    <input id="login-password" type="password" name="password" autocomplete="current-password" required>
  </div>
  <button class="btn primary" type="submit" style="width:100%;margin-top:6px">登录</button>
</form>"#,
        next = render::attr(next),
        username = render::attr(username),
    )
}

fn setup_form(username: &str) -> String {
    format!(
        r#"<form method="post" action="/setup" onsubmit="return validateSetup(this)">
  <div class="field-row"><label class="field" for="setup-username">账号</label>
    <input id="setup-username" type="text" name="username" value="{username}" autocomplete="username" required>
  </div>
  <div class="field-row"><label class="field" for="setup-password">登录密码</label>
    <input id="setup-password" type="password" name="password" autocomplete="new-password" minlength="8" required>
    <div class="muted small" style="margin-top:5px">至少 8 个字符，建议直接生成随机密码。</div>
  </div>
  <div class="field-row"><label class="field" for="setup-confirm">确认密码</label>
    <input id="setup-confirm" type="password" name="confirm" autocomplete="new-password" minlength="8" required>
  </div>
  <div class="actions" style="margin-bottom:14px">
    <button class="btn small" type="button" onclick="fillRandomPassword('setup-password','setup-confirm')">生成随机密码</button>
    <button class="btn small" type="button" onclick="togglePassword('setup-password')">显示/隐藏</button>
  </div>
  <button class="btn primary" type="submit" style="width:100%">保存并进入 Flux Music</button>
</form>
<script>
function fillRandomPassword(passwordId, confirmId) {{
  var chars = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*()-_=+';
  var bytes = new Uint32Array(40);
  crypto.getRandomValues(bytes);
  var value = '';
  for (var i = 0; i < bytes.length; i++) value += chars[bytes[i] % chars.length];
  var password = document.getElementById(passwordId);
  var confirm = document.getElementById(confirmId);
  if (password) password.value = value;
  if (confirm) confirm.value = value;
  if (password) {{ password.type = 'text'; password.focus(); password.select(); }}
}}
function togglePassword(id) {{
  var input = document.getElementById(id);
  if (!input) return;
  input.type = input.type === 'password' ? 'text' : 'password';
}}
function validateSetup(form) {{
  var password = form.querySelector('[name=password]').value;
  var confirm = form.querySelector('[name=confirm]').value;
  if (password.length < 8) {{ alert('密码至少需要 8 个字符'); return false; }}
  if (password !== confirm) {{ alert('两次输入的密码不一致'); return false; }}
  return true;
}}
</script>"#,
        username = render::attr(username),
    )
}

#[route(GET "/login")]
pub async fn login_page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let config = state.config.snapshot().auth;
    if !config.is_configured() {
        return Err(see_other("/setup").into());
    }
    if state.auth.is_session_valid(&session_token(cx)) {
        return Err(see_other("/").into());
    }
    let query = query_params::<AuthQuery>(cx)?;
    let next = safe_next(query.next.as_deref().unwrap_or("/"));
    let body = format!(
        r#"<div class="auth-brand"><span class="auth-logo">♪</span><div><strong>Flux Music</strong><span>本地音乐工作台</span></div></div>
<h1>登录</h1>
<p class="sub">使用配置文件中的账号密码进入。登录状态会在当前浏览器保持。</p>
{flash}
{form}
<p class="auth-hint">账号密码在 <span class="mono">config.toml</span> 的 <span class="mono">[auth]</span> 中配置，登录后可在系统设置里修改。</p>"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        form = login_form(&next, ""),
    );
    Ok(Html(render::auth_page("登录", &body)))
}

#[route(POST "/login")]
pub async fn login(cx: &Cx, Form(form): Form<LoginForm>) -> Result<SeeOther> {
    let state = app(cx);
    let config = state.config.snapshot().auth;
    if !config.is_configured() {
        return Ok(see_other("/setup"));
    }
    if !state
        .auth
        .verify_credentials(&config, &form.username, &form.password)
    {
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        return Ok(see_other(format!(
            "/login?err={}&next={}",
            encode("账号或密码错误"),
            encode(&safe_next(&form.next))
        )));
    }
    let token = state.auth.create_session(&config);
    set_session_cookie(cx, &token, &config);
    Ok(see_other(safe_next(&form.next)))
}

#[route(GET "/setup")]
pub async fn setup_page(cx: &Cx) -> Result<Html<String>> {
    let state = app(cx);
    let config = state.config.snapshot().auth;
    if config.is_configured() {
        return Err(see_other("/login").into());
    }
    let query = query_params::<AuthQuery>(cx)?;
    let body = format!(
        r#"<div class="auth-brand"><span class="auth-logo">♪</span><div><strong>Flux Music</strong><span>本地音乐工作台</span></div></div>
<h1>初始化登录</h1>
<p class="sub">首次使用请设置登录账号和密码。密码至少 8 位，保存后写入配置文件。</p>
{flash}
{form}
<p class="auth-hint">也可以跳过本页，直接在 <span class="mono">config.toml</span> 的 <span class="mono">[auth]</span> 中填写账号密码后重启应用。</p>"#,
        flash = render::flash(query.msg.as_deref(), query.err.as_deref()),
        form = setup_form(&config.username),
    );
    Ok(Html(render::auth_page("初始化登录", &body)))
}

#[route(POST "/setup")]
pub async fn setup(cx: &Cx, Form(form): Form<SetupForm>) -> Result<SeeOther> {
    let state = app(cx);
    let mut config = state.config.snapshot();
    if config.auth.is_configured() {
        return Ok(see_other("/login"));
    }
    let username = form.username.trim();
    if username.is_empty() {
        return Ok(see_other(format!(
            "/setup?err={}",
            encode("登录账号不能为空")
        )));
    }
    if form.password != form.confirm {
        return Ok(see_other(format!(
            "/setup?err={}",
            encode("两次输入的密码不一致")
        )));
    }
    if let Some(problem) = AuthConfig::password_problem(&form.password) {
        return Ok(see_other(format!("/setup?err={}", encode(&problem))));
    }
    config.auth.username = username.to_string();
    config.auth.password = form.password;
    if let Err(error) = state.config.replace(config.clone()) {
        return Ok(see_other(format!(
            "/setup?err={}",
            encode(&error.user_message())
        )));
    }
    let token = state.auth.create_session(&config.auth);
    set_session_cookie(cx, &token, &config.auth);
    Ok(see_other("/"))
}

#[route(POST "/logout")]
pub async fn logout(cx: &Cx) -> Result<SeeOther> {
    let state = app(cx);
    let token = session_token(cx);
    state.auth.remove_session(&token);
    clear_session_cookie(cx);
    Ok(see_other("/login?msg=已退出登录"))
}

#[route(POST "/settings/auth")]
pub async fn update_credentials(cx: &Cx, Form(form): Form<AuthSettingsForm>) -> Result<SeeOther> {
    let state = app(cx);
    let mut config = state.config.snapshot();
    if !config.auth.is_configured() {
        return Ok(see_other("/setup"));
    }
    if !state
        .auth
        .verify_credentials(&config.auth, &config.auth.username, &form.current_password)
    {
        return Ok(see_other(format!(
            "/settings?err={}",
            encode("当前密码不正确，账号密码未修改")
        )));
    }
    let username = form.username.trim();
    if username.is_empty() {
        return Ok(see_other(format!(
            "/settings?err={}",
            encode("登录账号不能为空")
        )));
    }
    if !form.new_password.is_empty() {
        if form.new_password != form.confirm_password {
            return Ok(see_other(format!(
                "/settings?err={}",
                encode("两次输入的新密码不一致")
            )));
        }
        if let Some(problem) = AuthConfig::password_problem(&form.new_password) {
            return Ok(see_other(format!("/settings?err={}", encode(&problem))));
        }
        config.auth.password = form.new_password;
    }
    config.auth.username = username.to_string();
    if let Err(error) = state.config.replace(config) {
        return Ok(see_other(format!(
            "/settings?err={}",
            encode(&error.user_message())
        )));
    }
    // 账号或密码变化后，旧会话立即失效。
    state.auth.clear_sessions();
    clear_session_cookie(cx);
    Ok(see_other("/login?msg=账号密码已更新，请重新登录"))
}

/// 全站鉴权层。登录页、初始化页、登出与健康检查保持公开。
pub struct AuthLayer {
    config: Arc<ConfigManager>,
    auth: Arc<AuthService>,
}

impl AuthLayer {
    pub fn new(config: Arc<ConfigManager>, auth: Arc<AuthService>) -> Self {
        Self { config, auth }
    }
}

fn normalized_path(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        "/"
    } else {
        path
    }
}

fn is_public(path: &str) -> bool {
    matches!(
        path,
        "/login" | "/setup" | "/logout" | "/api/health" | "/favicon.ico"
    )
}

fn is_api_like(path: &str) -> bool {
    path.starts_with("/api/")
        || path == "/tasks/rows"
        || path.starts_with("/player/stream")
        || path.starts_with("/player/cached")
}

impl Layer for AuthLayer {
    fn path(&self) -> Option<&Path> {
        Some(Path::ROOT)
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let path = normalized_path(request::uri(cx).path());
            if is_public(path) {
                return next.run(cx, body).await;
            }

            let config = self.config.snapshot().auth;
            if !config.is_configured() {
                return Err(see_other(format!("/setup?next={}", encode(&query_next(cx)))).into());
            }
            if self.auth.is_session_valid(&session_token(cx)) {
                return next.run(cx, body).await;
            }
            if is_api_like(path) {
                return Err(unauthorized().into());
            }
            Err(see_other(format!("/login?next={}", encode(&query_next(cx)))).into())
        })
    }
}
