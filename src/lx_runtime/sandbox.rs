//! QuickJS sandbox that executes LX Music source scripts.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine};
use rand::RngCore;
use rquickjs::{
    promise::{Promise, PromiseState},
    CatchResultExt, Context, Ctx, Function, Runtime, Value,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{
    config::app_config::NetworkConfig,
    core::quality::Quality,
    error::{AppError, Result},
    lx_runtime::{
        event_bus::{LxAction, LxInitInfo},
        http::HttpBridge,
        lx_global::LX_PRELUDE,
    },
};

#[derive(Debug, Clone)]
pub struct LxSandboxConfig {
    pub timeout: Duration,
    pub memory_limit: usize,
    pub stack_size: usize,
}

impl Default for LxSandboxConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            memory_limit: 64 * 1024 * 1024,
            stack_size: 2 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScriptRuntimeInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub homepage: String,
}

#[derive(Clone)]
pub struct LxRuntime {
    http: Arc<HttpBridge>,
    config: LxSandboxConfig,
}

fn http_timeout(runtime_timeout: Duration) -> Duration {
    let millis = runtime_timeout.as_millis().saturating_sub(2_000).max(1_000);
    Duration::from_millis(millis as u64)
}

impl std::fmt::Debug for LxRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LxRuntime")
            .field("timeout", &self.config.timeout)
            .finish()
    }
}

impl LxRuntime {
    pub fn new(network: &NetworkConfig, timeout_secs: u64) -> Result<Self> {
        let timeout = Duration::from_secs(timeout_secs.max(1));
        let http = HttpBridge::with_timeout(network, http_timeout(timeout))?;
        Ok(Self {
            http: Arc::new(http),
            config: LxSandboxConfig {
                timeout,
                ..Default::default()
            },
        })
    }

    pub fn with_timeout(network: &NetworkConfig, timeout: Duration) -> Result<Self> {
        let http = HttpBridge::with_timeout(network, http_timeout(timeout))?;
        Ok(Self {
            http: Arc::new(http),
            config: LxSandboxConfig {
                timeout,
                ..Default::default()
            },
        })
    }

    pub fn timeout(&self) -> Duration {
        self.config.timeout
    }

    /// Evaluates the script and waits for `send(EVENT_NAMES.inited, ...)`.
    pub async fn init_script(&self, script: &str, info: &ScriptRuntimeInfo) -> Result<LxInitInfo> {
        let runtime = self.clone();
        let script = script.to_string();
        let info = info.clone();
        let value = tokio::task::spawn_blocking(move || {
            runtime.execute_blocking(&script, &info, None, "", JsonValue::Null)
        })
        .await
        .map_err(|error| AppError::script(format!("音源执行线程失败：{error}")))??;
        Ok(LxInitInfo::from_value(&value))
    }

    /// Sends a LX `request` event to the script and returns the raw result.
    pub async fn request(
        &self,
        script: &str,
        info: &ScriptRuntimeInfo,
        source: &str,
        action: LxAction,
        payload: JsonValue,
    ) -> Result<JsonValue> {
        let runtime = self.clone();
        let script = script.to_string();
        let info = info.clone();
        let source = source.to_string();
        tokio::task::spawn_blocking(move || {
            runtime.execute_blocking(&script, &info, Some(action), &source, payload)
        })
        .await
        .map_err(|error| AppError::script(format!("音源执行线程失败：{error}")))?
    }

    fn execute_blocking(
        &self,
        script: &str,
        info: &ScriptRuntimeInfo,
        action: Option<LxAction>,
        source: &str,
        payload: JsonValue,
    ) -> Result<JsonValue> {
        let deadline = Instant::now() + self.config.timeout;
        let runtime = Runtime::new().map_err(|error| AppError::script(error.to_string()))?;
        runtime.set_memory_limit(self.config.memory_limit);
        runtime.set_max_stack_size(self.config.stack_size);
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));

        let context =
            Context::full(&runtime).map_err(|error| AppError::script(error.to_string()))?;
        let result = context.with(|ctx| {
            let globals = ctx.globals();
            let http = self.http.clone();
            let http_fn = Function::new(ctx.clone(), move |payload: String| -> String {
                http.handle_json(&payload)
            })
            .map_err(|error| AppError::script(error.to_string()))?;
            globals
                .set("__lx_http", http_fn)
                .map_err(|error| AppError::script(error.to_string()))?;

            let md5_fn = Function::new(ctx.clone(), |text: String| -> String {
                use md5::{Digest, Md5};
                let digest = Md5::digest(text.as_bytes());
                digest.iter().map(|byte| format!("{byte:02x}")).collect()
            })
            .map_err(|error| AppError::script(error.to_string()))?;
            globals
                .set("__lx_md5", md5_fn)
                .map_err(|error| AppError::script(error.to_string()))?;

            let random_fn = Function::new(ctx.clone(), |size: usize| -> String {
                let size = size.clamp(1, 4096);
                let mut bytes = vec![0u8; size];
                rand::thread_rng().fill_bytes(&mut bytes);
                STANDARD.encode(bytes)
            })
            .map_err(|error| AppError::script(error.to_string()))?;
            globals
                .set("__lx_random", random_fn)
                .map_err(|error| AppError::script(error.to_string()))?;

            let info_json =
                serde_json::to_string(info).map_err(|error| AppError::script(error.to_string()))?;
            globals
                .set("__lx_script_info_json", info_json)
                .map_err(|error| AppError::script(error.to_string()))?;

            ctx.eval::<(), _>(LX_PRELUDE)
                .catch(&ctx)
                .map_err(|error| AppError::script(format!("LX 运行环境初始化失败：{error}")))?;
            ctx.eval::<(), _>(script)
                .catch(&ctx)
                .map_err(|error| AppError::script(format!("音源脚本执行失败：{error}")))?;

            let call_result = match action {
                None => {
                    let init: Function = globals
                        .get("__lx_init")
                        .map_err(|error| AppError::script(error.to_string()))?;
                    let promise: Promise = init
                        .call(())
                        .map_err(|error| AppError::script(error.to_string()))?;
                    promise_to_value(
                        &ctx,
                        promise,
                        deadline,
                        "音源初始化超时（未发送 inited 事件）",
                    )
                }
                Some(action) => {
                    let payload = serde_json::json!({
                        "source": source,
                        "action": action.as_str(),
                        "info": payload,
                    });
                    let payload_json = serde_json::to_string(&payload)
                        .map_err(|error| AppError::script(error.to_string()))?;
                    let call: Function = globals
                        .get("__lx_call")
                        .map_err(|error| AppError::script(error.to_string()))?;
                    let promise: Promise = call
                        .call((payload_json,))
                        .map_err(|error| AppError::script(error.to_string()))?;
                    promise_to_value(
                        &ctx,
                        promise,
                        deadline,
                        &format!("音源 {} 操作超时", action.label()),
                    )
                }
            }?;

            value_to_json(&ctx, call_result)
        })?;
        Ok(result)
    }
}

fn promise_to_value<'js>(
    ctx: &Ctx<'js>,
    promise: Promise<'js>,
    deadline: Instant,
    timeout_message: &str,
) -> Result<Value<'js>> {
    loop {
        if Instant::now() >= deadline {
            return Err(AppError::script(timeout_message.to_string()));
        }
        run_due_timers(ctx)?;
        if promise.state() == PromiseState::Pending {
            if let Err(error) = ctx.drain_jobs() {
                return Err(AppError::script(format!("音源脚本运行失败：{error:?}")));
            }
        }
        match promise.result::<Value>() {
            Some(Ok(value)) => return Ok(value),
            Some(Err(_)) => {
                let caught = ctx.catch();
                let message = error_text(ctx, caught);
                return Err(AppError::script(format!("音源脚本返回错误：{message}")));
            }
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

fn run_due_timers<'js>(ctx: &Ctx<'js>) -> Result<()> {
    let timers: Function = ctx
        .globals()
        .get("__lx_run_timers")
        .map_err(|error| AppError::script(error.to_string()))?;
    timers
        .call::<_, ()>(())
        .map_err(|error| AppError::script(format!("音源定时器执行失败：{error}")))?;
    Ok(())
}

/// `JSON.stringify(new Error('boom'))` is `"{}"`, which used to make every
/// rejected script error look identical. Ask the JS shim for a readable
/// Error/object/string description instead.
fn error_text<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> String {
    let text = ctx
        .globals()
        .get::<_, Function>("__lx_error_text")
        .and_then(|function| function.call((value,)));
    text.unwrap_or_else(|_| "未知脚本错误".to_string())
}

fn value_to_json<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<JsonValue> {
    let stringify: Function = ctx
        .globals()
        .get("__lx_json")
        .map_err(|error| AppError::script(error.to_string()))?;
    let text: String = stringify
        .call((value,))
        .map_err(|error| AppError::script(error.to_string()))?;
    let value: JsonValue = serde_json::from_str(&text)
        .map_err(|error| AppError::script(format!("音源返回值不是合法 JSON：{error}")))?;
    if let Some(error) = value.get("__lx_error").and_then(JsonValue::as_str) {
        return Err(AppError::script(error.to_string()));
    }
    Ok(value)
}

/// Convenience wrapper used by the source repository health checks.
pub fn qualities_from_init(info: &LxInitInfo) -> Vec<Quality> {
    info.qualities.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = r#"
const { EVENT_NAMES, on, send } = globalThis.lx;
const qualitys = { '320k': '320', flac: 'flac' };

on(EVENT_NAMES.request, async ({ source, action, info }) => {
  if (action === 'musicSearch' || action === 'search') {
    return {
      list: [
        { songmid: 'm1', name: '晴天', singer: '周杰伦', albumName: '叶惠美', interval: 269 },
        { songmid: 'm2', name: '夜曲', singer: '周杰伦', albumName: '十一月的萧邦', interval: 226 }
      ]
    };
  }
  if (action === 'musicUrl') {
    await Promise.resolve();
    return { url: 'https://example.com/' + info.musicInfo.songmid + '.flac', type: 'flac', size: 1024 };
  }
  if (action === 'lyric') return '[00:00.00]晴天';
  if (action === 'pic') return 'https://example.com/cover.jpg';
  return null;
});

send(EVENT_NAMES.inited, {
  status: true,
  sources: { test: { name: '测试' } },
  qualitys
});
"#;

    fn runtime() -> LxRuntime {
        LxRuntime::with_timeout(&NetworkConfig::default(), Duration::from_secs(5)).unwrap()
    }

    fn info() -> ScriptRuntimeInfo {
        ScriptRuntimeInfo {
            id: "demo".to_string(),
            name: "Demo".to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn reports_real_script_error_message() {
        let script = r#"
const { EVENT_NAMES, on, send } = globalThis.lx;
send(EVENT_NAMES.inited, { status: true, sources: { test: {} } });
on(EVENT_NAMES.request, () => {
  throw new Error('provider rejected the request');
});
"#;
        let runtime = runtime();
        runtime.init_script(script, &info()).await.unwrap();
        let error = runtime
            .request(
                script,
                &info(),
                "test",
                LxAction::MusicUrl,
                serde_json::json!({"type": "128k", "musicInfo": {}}),
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("provider rejected the request"),
            "错误信息丢失了脚本原因：{error}"
        );
    }

    #[tokio::test]
    async fn timer_wait_does_not_reject_immediately() {
        let script = r#"
const { EVENT_NAMES, on, send } = globalThis.lx;
send(EVENT_NAMES.inited, { status: true, sources: { test: {} } });
on(EVENT_NAMES.request, () => new Promise((resolve, reject) => {
  const timer = setTimeout(() => reject(new Error('request timeout')), 300);
  Promise.resolve().then(() => {
    clearTimeout(timer);
    resolve({ url: 'https://example.com/timer.flac', type: 'flac' });
  });
}));
"#;
        let runtime = runtime();
        runtime.init_script(script, &info()).await.unwrap();
        let value = runtime
            .request(
                script,
                &info(),
                "test",
                LxAction::MusicUrl,
                serde_json::json!({"type": "flac", "musicInfo": {}}),
            )
            .await
            .unwrap();
        assert!(value.get("url").is_some());
    }

    #[tokio::test]
    async fn initializes_and_handles_requests() {
        let runtime = runtime();
        let init = runtime.init_script(SCRIPT, &info()).await.unwrap();
        assert!(init.status);
        assert_eq!(init.sources, vec!["test"]);
        assert_eq!(init.qualities, vec![Quality::High, Quality::Lossless]);

        let search = runtime
            .request(
                SCRIPT,
                &info(),
                "test",
                LxAction::Search,
                serde_json::json!({"keyword": "周杰伦", "page": 1}),
            )
            .await
            .unwrap();
        let tracks =
            crate::lx_runtime::normalize::normalize_search(&search, "test", &init.qualities);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "晴天");

        let stream = runtime
            .request(
                SCRIPT,
                &info(),
                "test",
                LxAction::MusicUrl,
                serde_json::json!({"type": "flac", "musicInfo": tracks[0].raw.clone().unwrap()}),
            )
            .await
            .unwrap();
        let stream =
            crate::lx_runtime::normalize::normalize_stream(&stream, Quality::Lossless, "test")
                .unwrap();
        assert!(stream.url.ends_with("m1.flac"));

        let lyric = runtime
            .request(
                SCRIPT,
                &info(),
                "test",
                LxAction::Lyric,
                serde_json::json!({}),
            )
            .await
            .unwrap();
        assert!(lyric.as_str().unwrap().contains("晴天"));

        let pic = runtime
            .request(
                SCRIPT,
                &info(),
                "test",
                LxAction::Pic,
                serde_json::json!({}),
            )
            .await
            .unwrap();
        assert_eq!(pic.as_str().unwrap(), "https://example.com/cover.jpg");
    }

    #[tokio::test]
    async fn supports_browser_globals_during_init() {
        let script = r#"
            const { EVENT_NAMES, on, send } = globalThis.lx;
            on(EVENT_NAMES.request, () => null);
            console.log('booting');
            setTimeout(() => {
                send(EVENT_NAMES.inited, { sources: { test: { name: '测试' } } });
            }, 0);
        "#;
        let init = runtime().init_script(script, &info()).await.unwrap();
        assert!(init.status);
        assert_eq!(init.sources, vec!["test"]);
    }

    #[tokio::test]
    async fn accepts_inited_without_status() {
        let script = SCRIPT.replace("status: true,", "");
        let init = runtime().init_script(&script, &info()).await.unwrap();
        assert!(init.status);
        assert_eq!(init.sources, vec!["test"]);
    }

    #[tokio::test]
    async fn rejects_invalid_init_status() {
        let script = SCRIPT.replace("status: true", "status: false");
        let info = runtime().init_script(&script, &info()).await.unwrap();
        assert!(!info.status);
    }

    #[tokio::test]
    async fn interrupts_infinite_scripts() {
        let script = r#"
            const { EVENT_NAMES, on, send } = globalThis.lx;
            on(EVENT_NAMES.request, () => null);
            send(EVENT_NAMES.inited, { status: true, sources: {}, qualitys: {} });
            while (true) {}
        "#;
        let runtime =
            LxRuntime::with_timeout(&NetworkConfig::default(), Duration::from_millis(300)).unwrap();
        let start = Instant::now();
        let result = runtime.init_script(script, &info()).await;
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn buffer_shim_works() {
        let script = r#"
            const { EVENT_NAMES, on, send } = globalThis.lx;
            on(EVENT_NAMES.request, ({ action }) => {
              if (action === 'musicSearch' || action === 'search') {
                const text = Buffer.from('5pel5pyf', 'base64').toString('utf8');
                const encoded = Buffer.from('晴天').toString('base64');
                return { list: [{ songmid: 'x', name: text + ':' + encoded, singer: 'a' }] };
              }
              return null;
            });
            send(EVENT_NAMES.inited, { status: true, sources: { test: {} }, qualitys: { '320k': '320' } });
        "#;
        let runtime = runtime();
        let init = runtime.init_script(script, &info()).await.unwrap();
        let value = runtime
            .request(
                script,
                &info(),
                "test",
                LxAction::Search,
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let tracks =
            crate::lx_runtime::normalize::normalize_search(&value, "test", &init.qualities);
        assert_eq!(tracks[0].title, "日期:5pm05aSp");
    }
}
