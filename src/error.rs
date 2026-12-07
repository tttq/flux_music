//! Unified error type used across the application.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("配置错误：{0}")]
    Config(String),

    #[error("I/O 错误：{0}")]
    Io(#[from] std::io::Error),

    #[error("数据库错误：{0}")]
    Database(#[from] sqlx::Error),

    #[error("数据库迁移失败：{0}")]
    Migration(String),

    #[error("网络请求失败：{0}")]
    Http(#[from] reqwest::Error),

    #[error("JSON 处理失败：{0}")]
    Json(#[from] serde_json::Error),

    #[error("TOML 解析失败：{0}")]
    TomlDecode(#[from] toml::de::Error),

    #[error("TOML 序列化失败：{0}")]
    TomlEncode(#[from] toml::ser::Error),

    #[error("音频标签处理失败：{0}")]
    AudioTag(#[from] lofty::error::LoftyError),

    #[error("音源脚本运行失败：{0}")]
    Script(String),

    #[error("音源不可用：{0}")]
    Provider(String),

    #[error("下载超时：{0}")]
    Timeout(String),

    /// A failure reported by an external service (for example fnOS Music).
    /// Its message is already user-facing and should not be prefixed with
    /// "音源不可用".
    #[error("{0}")]
    Integration(String),

    #[error("资源不存在：{0}")]
    NotFound(String),

    #[error("操作已取消")]
    Cancelled,

    #[error("请求参数无效：{0}")]
    BadRequest(String),

    #[error("不支持的操作：{0}")]
    Unsupported(String),

    #[error("内部错误：{0}")]
    Internal(String),
}

impl AppError {
    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }

    pub fn script(message: impl Into<String>) -> Self {
        Self::Script(message.into())
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn provider(message: impl Into<String>) -> Self {
        Self::Provider(message.into())
    }

    pub fn download_timeout(message: impl Into<String>) -> Self {
        Self::Timeout(message.into())
    }

    pub fn integration(message: impl Into<String>) -> Self {
        Self::Integration(message.into())
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }

    /// A short, user friendly description that is safe to show in the UI.
    pub fn user_message(&self) -> String {
        self.to_string()
    }
}

impl From<figment::Error> for AppError {
    fn from(value: figment::Error) -> Self {
        Self::Config(value.to_string())
    }
}

impl From<rquickjs::Error> for AppError {
    fn from(value: rquickjs::Error) -> Self {
        Self::Script(value.to_string())
    }
}

impl From<chrono::ParseError> for AppError {
    fn from(value: chrono::ParseError) -> Self {
        Self::Config(format!("时间格式错误：{value}"))
    }
}

impl From<tokio_cron_scheduler::JobSchedulerError> for AppError {
    fn from(value: tokio_cron_scheduler::JobSchedulerError) -> Self {
        Self::Internal(format!("调度器错误：{value}"))
    }
}

impl From<aes_gcm::Error> for AppError {
    fn from(_: aes_gcm::Error) -> Self {
        Self::Internal("账号凭证加解密失败".to_string())
    }
}
