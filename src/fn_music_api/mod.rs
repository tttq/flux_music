//! 飞牛音乐（trim.music）协议兼容层。
//!
//! 官方「飞牛音乐」手机 App、桌面客户端都是直连 HTTP API 的原生客户端，
//! 用户在客户端里填写服务器地址、账号和密码即可连接。这个模块把 Flux Music
//! 伪装成同样的服务：实现官方 `/api/v1/**` 协议（`{code,msg,data}` 包络、
//! `music-token` Cookie 鉴权、固定字段命名），数据来自 Flux Music 自己的
//! 音乐索引与本地歌单。
//!
//! 路由同时挂在 `/api/v1/**` 与 `/music/api/v1/**` 两个前缀下：后者由
//! `handlers::music_prefix` 内部改写过来，因此客户端里填
//! `http://<NAS>:3080` 或 `http://<NAS>:3080/music` 都能连上。

pub mod cover;
pub mod handlers;
pub mod library;
pub mod metadata;
pub mod nas_oauth;
pub mod online;
pub mod playlists;
pub mod protocol;
pub mod session;
pub mod transcode;

use topcoat::router::RouterBuilder;

/// 把兼容层的路由挂到路由器上。
pub fn register(builder: RouterBuilder) -> RouterBuilder {
    handlers::register(builder)
}
