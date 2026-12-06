//! Console commands (room/vol/gap/latest/read/quit).

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::shared::Shared;
pub(crate) fn console_loop(shared: Arc<Shared>, base: PathBuf) {
    use std::io::BufRead;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let parts: Vec<String> = line.split_whitespace().map(|s| s.to_string()).collect();
        if parts.is_empty() {
            continue;
        }
        let on = |v: &str| matches!(v, "on" | "1" | "true" | "开");
        match parts[0].as_str() {
            "help" | "?" => println!(
                "指令: room <抖音房号> | biliroom <B站房号> | vol <0-100> | gap <秒> | latest on|off | read <comments|gifts|joins|follows|likes|guards|superchats> on|off | quit"
            ),
            "room" => {
                if let Some(v) = parts.get(1) {
                    let id = v.clone();
                    shared.update(&base, |c| c.douyin.room_id = id.clone());
                    println!("抖音直播间 → {id}（热重连）");
                }
            }
            "biliroom" => {
                if let Some(v) = parts.get(1) {
                    let id = v.clone();
                    shared.update(&base, |c| c.bilibili.room_id = id.clone());
                    println!("B站直播间 → {id}（热重连）");
                }
            }
            "vol" | "volume" => {
                if let Some(v) = parts.get(1).and_then(|x| x.parse::<f64>().ok()) {
                    let v = (v / 100.0).clamp(0.0, 1.0);
                    shared.update(&base, |c| c.tts.volume = v);
                    println!("音量 {:.0}%", v * 100.0);
                }
            }
            "gap" => {
                if let Some(v) = parts.get(1).and_then(|x| x.parse::<f64>().ok()) {
                    let v = v.clamp(0.0, 120.0);
                    shared.update(&base, |c| c.tts.gap_seconds = v);
                    println!("朗读间隔 {v}s");
                }
            }
            "latest" => {
                if let Some(v) = parts.get(1) {
                    let v = on(v);
                    shared.update(&base, |c| c.tts.latest_only = v);
                    println!("只读最新弹幕 = {v}");
                }
            }
            "read" => {
                if let (Some(flag), Some(v)) = (parts.get(1), parts.get(2)) {
                    let v = on(v);
                    shared.update(&base, |c| match flag.as_str() {
                        "comments" => c.read.comments = v,
                        "gifts" => c.read.gifts = v,
                        "joins" => c.read.joins = v,
                        "follows" => c.read.follows = v,
                        "likes" => c.read.likes = v,
                        "guards" => c.read.guards = v,
                        "superchats" => c.read.superchats = v,
                        _ => {}
                    });
                    println!("read.{flag} = {v}");
                }
            }
            "quit" | "q" | "exit" => {
                shared.stop.store(true, Ordering::SeqCst);
                break;
            }
            _ => {}
        }
    }
}
