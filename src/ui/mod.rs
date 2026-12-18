//! Topcoat SSR web UI: six pages, HTMX fragments and JSON endpoints.

pub mod accounts;
pub mod api;
pub mod auth;
pub mod home;
pub mod player;
pub mod playlists;
pub mod render;
pub mod schedule;
pub mod search;
pub mod settings;
pub mod sources;
pub mod tasks;

use topcoat::{cookie::CookieLayer, router::Router};

use crate::app::AppState;

pub fn router(state: AppState) -> Router {
    let auth_layer = auth::AuthLayer::new(state.config.clone(), state.auth.clone());
    let builder = Router::builder()
        .with(state)
        .route(auth::login_page)
        .route(auth::login)
        .route(auth::setup_page)
        .route(auth::setup)
        .route(auth::logout)
        .route(auth::update_credentials)
        .route(home::dashboard)
        .route(search::page)
        .route(search::download)
        .route(home::preview)
        .route(home::download)
        .route(tasks::page)
        .route(tasks::fragment)
        .route(tasks::cancel)
        .route(tasks::pause)
        .route(tasks::resume_task)
        .route(tasks::retry)
        .route(tasks::retry_failed)
        .route(tasks::delete_selected)
        .route(tasks::delete_one)
        .route(tasks::delete_completed)
        .route(tasks::delete_failed)
        .route(tasks::cancel_batch)
        .route(tasks::pause_batch)
        .route(tasks::resume_batch)
        .route(tasks::resume)
        .route(tasks::clear)
        .route(playlists::page)
        .route(playlists::refresh)
        .route(playlists::import)
        .route(playlists::import_csv)
        .route(playlists::add_chart)
        .route(playlists::detail)
        .route(playlists::export_m3u8)
        .route(playlists::sync_fnmusic)
        .route(playlists::download)
        .route(playlists::download_selected)
        .route(playlists::cache)
        .route(playlists::import_local)
        .route(playlists::import_local_all)
        .route(playlists::cache_all)
        .route(playlists::delete)
        .route(player::resolve)
        .route(player::prefetch)
        .route(player::stream)
        .route(player::cached_stream)
        .route(player::local_stream)
        .route(schedule::page)
        .route(schedule::create)
        .route(schedule::toggle)
        .route(schedule::delete)
        .route(schedule::run_now)
        .route(sources::page)
        .route(sources::sync)
        .route(sources::test)
        .route(sources::test_all)
        .route(sources::test_search)
        .route(sources::manual_test)
        .route(sources::toggle)
        .route(sources::rollback)
        .route(sources::preview)
        .route(sources::import)
        .route(accounts::page)
        .route(accounts::add)
        .route(accounts::set_active)
        .route(accounts::select)
        .route(accounts::delete)
        .route(accounts::qr_create)
        .route(accounts::qr_poll)
        .route(accounts::official_start)
        .route(accounts::official_poll)
        .route(settings::page)
        .route(settings::save)
        .route(settings::create_user)
        .route(settings::edit_user)
        .route(settings::delete_user)
        .route(settings::reset_paths)
        .route(settings::clear_music_index)
        .route(settings::rebuild_music_index)
        .route(settings::sync_playlists)
        .route(settings::save_fn_music)
        .route(settings::save_fn_music_server)
        .route(settings::save_playback_cache)
        .route(settings::clear_playback_cache)
        .route(settings::test_fn_music)
        .route(settings::sync_fn_music)
        .route(settings::save_update)
        .route(settings::check_update)
        .route(settings::install_update)
        .route(api::health_api)
        .route(api::progress_api)
        .route(api::stats_api)
        .route(api::tasks_api)
        .route(api::cron_preview)
        .route(api::search_api)
        .route(api::providers_api)
        .route(api::update_api);
    // 飞牛音乐协议兼容层：官方客户端直连 `/api/v1/**`。
    let builder = crate::fn_music_api::register(builder);
    builder
        // CookieLayer 必须最后注册：同一路径下后注册的层在最外层，
        // 这样鉴权层返回重定向时也能写入/清除 Cookie。
        .layer(auth_layer)
        .layer(CookieLayer::new())
        .build()
}
