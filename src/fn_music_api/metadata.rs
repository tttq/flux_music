//! 飞牛音乐兼容层的封面 / 歌词短缓存。
//!
//! 音乐库经常放在飞牛远程挂载或机械盘上；列表页一屏几十首时，逐首用
//! lofty 读取完整音频文件会让封面和歌词请求排队，表现为“获取音乐信息很卡”。
//! 这里把读到的图片字节和歌词文本缓存起来，并在列表分页时后台预热当前页，
//! 命中后不再触碰远程文件。

use std::{collections::HashMap, sync::Arc};

use parking_lot::RwLock;

const MAX_ENTRIES: usize = 768;

#[derive(Clone)]
pub struct CachedImage {
    pub bytes: Arc<Vec<u8>>,
    pub content_type: &'static str,
}

#[derive(Default)]
pub struct MetadataCache {
    covers: RwLock<HashMap<String, Option<CachedImage>>>,
    lyrics: RwLock<HashMap<String, Option<String>>>,
}

impl MetadataCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cover(&self, path: &str) -> Option<Option<CachedImage>> {
        self.covers.read().get(path).cloned()
    }

    pub fn has_cover(&self, path: &str) -> bool {
        self.covers.read().contains_key(path)
    }

    pub fn put_cover(&self, path: &str, image: Option<(Vec<u8>, &'static str)>) {
        let mut covers = self.covers.write();
        if covers.len() >= MAX_ENTRIES && !covers.contains_key(path) {
            covers.clear();
        }
        covers.insert(
            path.to_string(),
            image.map(|(bytes, content_type)| CachedImage {
                bytes: Arc::new(bytes),
                content_type,
            }),
        );
    }

    pub fn lyric(&self, path: &str) -> Option<Option<String>> {
        self.lyrics.read().get(path).cloned()
    }

    /// 文件被重下/改名覆盖后，旧歌词缓存不能继续返回，否则会出现
    /// “放 A 显示 B 的歌词”。缓存键带上文件修改时间和大小。
    pub fn lyric_for(&self, path: &str, version: &str) -> Option<Option<String>> {
        self.lyrics
            .read()
            .get(&versioned_key(path, version))
            .cloned()
    }

    pub fn has_lyric(&self, path: &str) -> bool {
        self.lyrics.read().contains_key(path)
    }

    pub fn put_lyric(&self, path: &str, lyric: Option<String>) {
        let mut lyrics = self.lyrics.write();
        if lyrics.len() >= MAX_ENTRIES && !lyrics.contains_key(path) {
            lyrics.clear();
        }
        lyrics.insert(path.to_string(), lyric);
    }

    pub fn put_lyric_for(&self, path: &str, version: &str, lyric: Option<String>) {
        let key = versioned_key(path, version);
        let mut lyrics = self.lyrics.write();
        if lyrics.len() >= MAX_ENTRIES && !lyrics.contains_key(&key) {
            lyrics.clear();
        }
        lyrics.insert(key, lyric);
    }

    pub fn cover_for(&self, path: &str, version: &str) -> Option<Option<CachedImage>> {
        self.covers
            .read()
            .get(&versioned_key(path, version))
            .cloned()
    }

    pub fn put_cover_for(&self, path: &str, version: &str, image: Option<(Vec<u8>, &'static str)>) {
        let key = versioned_key(path, version);
        let mut covers = self.covers.write();
        if covers.len() >= MAX_ENTRIES && !covers.contains_key(&key) {
            covers.clear();
        }
        covers.insert(
            key,
            image.map(|(bytes, content_type)| CachedImage {
                bytes: Arc::new(bytes),
                content_type,
            }),
        );
    }

    pub fn clear(&self) {
        self.covers.write().clear();
        self.lyrics.write().clear();
    }
}

fn versioned_key(path: &str, version: &str) -> String {
    format!("{path}\u{1f}{version}")
}
