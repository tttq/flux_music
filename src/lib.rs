//! 音乐批量下载系统核心库。
//!
//! 该 crate 同时提供可执行程序 `flux_music` 与可供测试/二次开发的库。

pub mod accounts;
pub mod app;
pub mod auth;
pub mod config;
pub mod core;
pub mod download_engine;
pub mod error;
pub mod fn_music_api;
pub mod library;
pub mod lx_runtime;
pub mod playback;
pub mod playlists;
pub mod progress;
pub mod providers;
pub mod scheduler;
pub mod storage;
pub mod ui;
pub mod update;

pub use error::{AppError, Result};
