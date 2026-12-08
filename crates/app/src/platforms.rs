//! Platform registry: enabled summary, connector spawners, structural-change diff.
//! Adding a platform means adding one spawner here (plus its connector crate).

use crate::shared::{DouyinScope, Shared};
use danmaku_bilibili::BilibiliClient;
use danmaku_core::config::Config;
use danmaku_douyin::DouyinClient;
use danmaku_kuaishou::KuaishouClient;
use danmaku_wechat::WechatClient;
use danmaku_youtube::YouTubeClient;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

pub(crate) struct SpawnCtx<'a> {
    pub cfg: &'a Config,
    pub shared: &'a Arc<Shared>,
    pub stop: &'a Arc<AtomicBool>,
    pub base: &'a Path,
    pub douyin_room: &'a Arc<RwLock<String>>,
    pub douyin_reconnect: &'a Arc<AtomicBool>,
    pub douyin_live_name: &'a Arc<RwLock<String>>,
    pub bilibili_room: &'a Arc<RwLock<String>>,
    pub bilibili_reconnect: &'a Arc<AtomicBool>,
}

type Spawner = fn(&SpawnCtx<'_>) -> Option<JoinHandle<()>>;

const SPAWNERS: &[Spawner] = &[
    spawn_douyin,
    spawn_bilibili,
    spawn_wechat,
    spawn_youtube,
    spawn_kuaishou,
];

/// Spawn every enabled platform; returns `(count, handles)`.
pub(crate) fn spawn_enabled(ctx: &SpawnCtx<'_>) -> (usize, Vec<JoinHandle<()>>) {
    let handles: Vec<JoinHandle<()>> = SPAWNERS.iter().filter_map(|f| f(ctx)).collect();
    (handles.len(), handles)
}

fn spawn_douyin(ctx: &SpawnCtx<'_>) -> Option<JoinHandle<()>> {
    let cfg = ctx.cfg;
    if !cfg.douyin.enabled || cfg.douyin.room_id.trim().is_empty() {
        return None;
    }
    let client = DouyinClient::new(
        ctx.douyin_room.clone(),
        cfg.douyin.clone(),
        ctx.base.to_path_buf(),
        ctx.stop.clone(),
        ctx.douyin_reconnect.clone(),
        ctx.douyin_live_name.clone(),
    );
    let s = ctx.shared.clone();
    Some(std::thread::spawn(move || {
        client.run_scoped(move |room, generation, event| {
            let scope = event.as_ref().map(|_| DouyinScope {
                room: room.to_owned(),
                generation,
            });
            s.set_douyin_scope(scope);
            if let Some(event) = event {
                s.dispatch(event.platform, &event.event);
            }
        });
    }))
}

fn spawn_bilibili(ctx: &SpawnCtx<'_>) -> Option<JoinHandle<()>> {
    let cfg = ctx.cfg;
    if !cfg.bilibili.enabled || cfg.bilibili.room_id.trim().is_empty() {
        return None;
    }
    let client = BilibiliClient::new(
        ctx.bilibili_room.clone(),
        cfg.bilibili.clone(),
        ctx.stop.clone(),
        ctx.bilibili_reconnect.clone(),
    );
    let s = ctx.shared.clone();
    Some(std::thread::spawn(move || {
        client.run(move |ed| s.dispatch(ed.platform, &ed.event));
    }))
}

fn spawn_wechat(ctx: &SpawnCtx<'_>) -> Option<JoinHandle<()>> {
    let cfg = ctx.cfg;
    if !cfg.wechat.enabled {
        return None;
    }
    let client = WechatClient::new(cfg.wechat.clone(), cfg.debug, ctx.stop.clone());
    let s = ctx.shared.clone();
    Some(std::thread::spawn(move || {
        client.run(move |ed| s.dispatch(ed.platform, &ed.event));
    }))
}

fn spawn_youtube(ctx: &SpawnCtx<'_>) -> Option<JoinHandle<()>> {
    let cfg = ctx.cfg;
    if !cfg.youtube.enabled {
        return None;
    }
    let target = if !cfg.youtube.video_id.trim().is_empty() {
        cfg.youtube.video_id.clone()
    } else {
        cfg.youtube.channel.clone()
    };
    if target.trim().is_empty() {
        return None;
    }
    let client = YouTubeClient::new(&target, cfg.youtube.clone(), ctx.stop.clone());
    let s = ctx.shared.clone();
    Some(std::thread::spawn(move || {
        client.run(move |ed| s.dispatch(ed.platform, &ed.event));
    }))
}

fn spawn_kuaishou(ctx: &SpawnCtx<'_>) -> Option<JoinHandle<()>> {
    let cfg = ctx.cfg;
    if !cfg.kuaishou.enabled || cfg.kuaishou.user_id.trim().is_empty() {
        return None;
    }
    let client = KuaishouClient::new(
        cfg.kuaishou.user_id.clone(),
        cfg.kuaishou.clone(),
        ctx.stop.clone(),
    );
    let s = ctx.shared.clone();
    Some(std::thread::spawn(move || {
        client.run(move |ed| s.dispatch(ed.platform, &ed.event));
    }))
}

/// Human-readable list of enabled platforms for the startup banner.
pub(crate) fn enabled_summaries(cfg: &Config) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    if cfg.douyin.enabled && !cfg.douyin.room_id.trim().is_empty() {
        parts.push(format!("抖音:{}", cfg.douyin.room_id.trim()));
    }
    if cfg.bilibili.enabled && !cfg.bilibili.room_id.trim().is_empty() {
        parts.push(format!("bilibili:{}", cfg.bilibili.room_id.trim()));
    }
    if cfg.wechat.enabled {
        parts.push(format!("视频号:cdp:{}", cfg.wechat.cdp_port));
    }
    if cfg.youtube.enabled {
        let t = if !cfg.youtube.video_id.trim().is_empty() {
            cfg.youtube.video_id.trim()
        } else {
            cfg.youtube.channel.trim()
        };
        if !t.is_empty() {
            parts.push(format!("YouTube:{t}"));
        }
    }
    if cfg.kuaishou.enabled && !cfg.kuaishou.user_id.trim().is_empty() {
        parts.push(format!("快手:{}", cfg.kuaishou.user_id.trim()));
    }
    parts
}

pub(crate) fn douyin_room_changed(old: &Config, new: &Config) -> bool {
    old.douyin.enabled && new.douyin.enabled && old.douyin.room_id != new.douyin.room_id
}

pub(crate) fn bilibili_room_changed(old: &Config, new: &Config) -> bool {
    old.bilibili.enabled && new.bilibili.enabled && old.bilibili.room_id != new.bilibili.room_id
}

/// SAPI file naming context: Douyin room only while Douyin is enabled;
/// otherwise Kuaishou user id, otherwise empty.
pub(crate) fn sapi_room_id(cfg: &Config) -> String {
    if cfg.douyin.enabled && !cfg.douyin.room_id.trim().is_empty() {
        cfg.douyin.room_id.clone()
    } else if cfg.kuaishou.enabled {
        cfg.kuaishou.user_id.clone()
    } else {
        String::new()
    }
}

/// Douyin room polling is only meaningful when Douyin is enabled and a room is set.
pub(crate) fn douyin_poll_enabled(cfg: &Config, room: &str) -> bool {
    cfg.douyin.enabled && !room.trim().is_empty()
}

/// Changes that need a restart (enable/disable, ports, cookies, targets).
pub(crate) fn structural_changed(old: &Config, new: &Config) -> bool {
    old.douyin.enabled != new.douyin.enabled
        || old.douyin.ws_base != new.douyin.ws_base
        || old.bilibili.enabled != new.bilibili.enabled
        || old.bilibili.cookie != new.bilibili.cookie
        || old.wechat.enabled != new.wechat.enabled
        || old.wechat.cdp_port != new.wechat.cdp_port
        || old.youtube.enabled != new.youtube.enabled
        || old.youtube.video_id != new.youtube.video_id
        || old.youtube.channel != new.youtube.channel
        || old.youtube.cookie != new.youtube.cookie
        || old.kuaishou.enabled != new.kuaishou.enabled
        || old.kuaishou.user_id != new.kuaishou.user_id
        || old.kuaishou.cookie != new.kuaishou.cookie
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_skip_empty_rooms() {
        let cfg = Config::default();
        assert!(enabled_summaries(&cfg).is_empty()); // douyin enabled but room empty
    }

    #[test]
    fn structural_diff_detects_connector_changes_not_read_settings() {
        let a = Config::default();
        let mut b = Config::default();
        b.read.comments = !a.read.comments;
        assert!(!structural_changed(&a, &b));
        b.kuaishou.enabled = true;
        assert!(structural_changed(&a, &b));
    }

    #[test]
    fn cookie_changes_are_structural() {
        let a = Config::default();
        let mut b = Config::default();
        b.bilibili.cookie = "SESSDATA=x".into();
        assert!(structural_changed(&a, &b));
        let mut c = Config::default();
        c.youtube.cookie = "SID=y".into();
        assert!(structural_changed(&a, &c));
    }

    #[test]
    fn disabled_douyin_does_not_poll_or_name() {
        let mut cfg = Config::default();
        cfg.douyin.room_id = "12345".into();
        cfg.kuaishou.enabled = true;
        cfg.kuaishou.user_id = "ks-user".into();
        assert!(douyin_poll_enabled(&cfg, &cfg.douyin.room_id));
        assert_eq!(sapi_room_id(&cfg), "12345");
        cfg.douyin.enabled = false;
        assert!(!douyin_poll_enabled(&cfg, &cfg.douyin.room_id));
        assert_eq!(sapi_room_id(&cfg), "ks-user");
        cfg.kuaishou.enabled = false;
        assert_eq!(sapi_room_id(&cfg), "");
    }

    #[test]
    fn room_change_requires_both_enabled() {
        let mut a = Config::default();
        a.douyin.room_id = "1".into();
        let mut b = a.clone();
        b.douyin.room_id = "2".into();
        assert!(douyin_room_changed(&a, &b));
        a.douyin.enabled = false;
        assert!(!douyin_room_changed(&a, &b));
    }
}
