//! Port of `reader.py` policy (pure, testable): nickname abbr/fallback, block/drop
//! words, dedupe, VIP gifters + TTL, gift phrase/tiering, template pools, Douyin
//! combo aggregation, and the DH forward throttle. Produces [`Action`]s that an
//! orchestrator sends to the digital-human bridge and/or TTS worker.

use danmaku_core::config::ReadCfg;
use danmaku_core::event::Event;
use danmaku_core::platform::Platform;
use danmaku_core::text::{abbr_nick, clean_text};
use rand::Rng;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub text: String,
    pub tag: String,
    pub priority: String,
    pub extra: Value,
}

impl Action {
    fn new(text: String, tag: impl Into<String>, priority: &str, extra: Value) -> Self {
        Action {
            text,
            tag: tag.into(),
            priority: priority.into(),
            extra,
        }
    }
}

/// Platform-normalized final gift. Emitted after combo aggregation, even when local
/// gift TTS is disabled, so external consumers can react without re-aggregating.
#[derive(Debug, Clone, PartialEq)]
pub struct SettledGift {
    pub platform: Platform,
    pub nick: String,
    pub uid: Option<String>,
    pub item: String,
    pub num: i64,
    pub value: i64,
    pub group: Option<String>,
}

pub struct Dedupe {
    seconds: f64,
    map: HashMap<String, f64>,
}

impl Dedupe {
    pub fn new(seconds: i64) -> Self {
        Self {
            seconds: (seconds.max(1)) as f64,
            map: HashMap::new(),
        }
    }
    pub fn should_read(&mut self, key: &str, now: f64) -> bool {
        if let Some(&last) = self.map.get(key) {
            if now - last < self.seconds {
                return false;
            }
        }
        self.map.insert(key.to_string(), now);
        if self.map.len() > 2000 {
            let cut = now - self.seconds * 2.0;
            self.map.retain(|_, v| *v >= cut);
        }
        true
    }
}

pub struct VipRegistry {
    ttl: f64,
    map: HashMap<String, f64>,
}

impl VipRegistry {
    pub fn new(ttl_minutes: i64) -> Self {
        Self {
            ttl: ((ttl_minutes as f64) * 60.0).max(60.0),
            map: HashMap::new(),
        }
    }
    pub fn register(&mut self, nick: &str, value: i64, need: i64, now: f64) {
        if !nick.is_empty() && value >= need {
            self.map.insert(nick.to_string(), now);
        }
    }
    pub fn is_vip(&mut self, nick: &str, now: f64) -> bool {
        if nick.is_empty() {
            return false;
        }
        match self.map.get(nick) {
            None => false,
            Some(ts) => {
                if now - ts > self.ttl {
                    self.map.remove(nick);
                    false
                } else {
                    true
                }
            }
        }
    }
}

#[derive(Default)]
pub struct TemplatePicker {
    last: HashMap<String, String>,
    by_nick: HashMap<String, String>,
}

impl TemplatePicker {
    fn remember(&mut self, kind: &str, who: &str, pick: &str) {
        self.last.insert(kind.to_string(), pick.to_string());
        if !who.is_empty() {
            if self.by_nick.len() > 2000 {
                self.by_nick.clear();
            }
            self.by_nick.insert(who.to_string(), pick.to_string());
        }
    }

    pub fn pick(&mut self, kind: &str, raw: &Value, who: &str) -> String {
        match raw {
            Value::Array(arr) => {
                let cand: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.to_string())
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if cand.is_empty() {
                    return String::new();
                }
                if cand.len() == 1 {
                    let p = cand[0].clone();
                    self.remember(kind, who, &p);
                    return p;
                }
                let last_all = self.last.get(kind).cloned().unwrap_or_default();
                let last_who = if who.is_empty() {
                    String::new()
                } else {
                    self.by_nick.get(who).cloned().unwrap_or_default()
                };
                let mut ok: Vec<String> = cand
                    .iter()
                    .filter(|x| **x != last_all && **x != last_who)
                    .cloned()
                    .collect();
                if ok.is_empty() {
                    ok = cand.iter().filter(|x| **x != last_all).cloned().collect();
                    if ok.is_empty() {
                        ok = cand.clone();
                    }
                }
                let idx = rand::thread_rng().gen_range(0..ok.len());
                let p = ok[idx].clone();
                self.remember(kind, who, &p);
                p
            }
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => String::new(),
        }
    }
}

struct DyAgg {
    source_group: Option<String>,
    name: String,
    uid: Option<String>,
    item: String,
    num: i64,
    value: i64,
    last: f64,
}

pub struct Policy {
    pub read: ReadCfg,
    dedupe: Dedupe,
    vip: VipRegistry,
    picker: TemplatePicker,
    dy: HashMap<String, DyAgg>,
    settlements: Vec<SettledGift>,
    combo_wait: f64,
    debug: bool,
}

impl Policy {
    pub fn new(read: ReadCfg, debug: bool) -> Self {
        let dedupe = Dedupe::new(read.dedupe_seconds);
        let vip = VipRegistry::new(read.vip_gift_ttl_minutes);
        let combo_wait = (read.gift_combo_wait_ms as f64 / 1000.0).max(0.3);
        Self {
            read,
            dedupe,
            vip,
            picker: TemplatePicker::default(),
            dy: HashMap::new(),
            settlements: Vec::new(),
            combo_wait,
            debug,
        }
    }

    pub fn take_settlements(&mut self) -> Vec<SettledGift> {
        std::mem::take(&mut self.settlements)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_gift(
        &mut self,
        platform: Platform,
        nick: &str,
        uid: Option<&str>,
        item: &str,
        num: i64,
        value: i64,
        group: Option<&str>,
    ) {
        let item = item.trim();
        self.settlements.push(SettledGift {
            platform,
            nick: nick.to_string(),
            uid: uid.map(str::to_owned),
            item: if item.is_empty() {
                "礼物".to_string()
            } else {
                item.to_string()
            },
            num: num.max(1),
            value,
            group: group.filter(|g| !g.is_empty()).map(str::to_owned),
        });
    }

    fn template(&self, kind: &str) -> Value {
        self.read
            .templates
            .get(kind)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn speak_nick(&self, nick: &str) -> String {
        if !self.read.abbr_nick {
            return nick.trim().to_string();
        }
        let ab = abbr_nick(nick);
        if !ab.is_empty() {
            return ab;
        }
        let pool: Vec<&String> = self
            .read
            .nick_fallback
            .iter()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if pool.is_empty() {
            String::new()
        } else {
            pool[rand::thread_rng().gen_range(0..pool.len())].clone()
        }
    }

    fn blocked(&self, nick: &str, content: &str) -> bool {
        if !nick.is_empty() && self.read.block_users.iter().any(|u| u == nick) {
            return true;
        }
        let words: Vec<&String> = self
            .read
            .block_words
            .iter()
            .filter(|w| !w.is_empty())
            .collect();
        if !words.is_empty() && !content.is_empty() {
            let low = content.to_lowercase();
            if words.iter().any(|w| low.contains(&w.to_lowercase())) {
                return true;
            }
        }
        false
    }

    fn tpl(
        &mut self,
        kind: &str,
        subs: &[(&str, String)],
        fallback: &str,
        pool: Option<Value>,
        who: &str,
    ) -> String {
        let raw = pool.unwrap_or_else(|| self.template(kind));
        let mut text = self.picker.pick(kind, &raw, who);
        if text.is_empty() {
            text = fallback.to_string();
        }
        for (k, v) in subs {
            text = text.replace(&format!("{{{k}}}"), v);
        }
        text
    }

    fn speak(&self, text: &str, tag: &str, priority: &str, extra: Value) -> Action {
        let mut t = text.trim().to_string();
        let limit = self.read.max_chars;
        if limit > 0 {
            t = t.chars().take(limit as usize).collect();
        }
        Action::new(t, tag, priority, extra)
    }

    /// Build the DH `extra` object, dropping empty/false values like `_dh_say`.
    fn extra(map: &[(&str, Value)]) -> Value {
        let mut out = Map::new();
        for (k, v) in map {
            let keep = match v {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::String(s) => !s.is_empty(),
                Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
                _ => true,
            };
            if keep {
                out.insert(k.to_string(), v.clone());
            }
        }
        if out.is_empty() {
            Value::Null
        } else {
            Value::Object(out)
        }
    }

    pub fn gift_phrase(item: &str, num: i64) -> String {
        let n = num.max(1);
        if n <= 1 {
            item.to_string()
        } else if n <= 99 {
            format!("{n}个{item}")
        } else {
            format!("一大堆{item}")
        }
    }

    pub fn gift_value(
        &self,
        platform: Platform,
        diamond: Option<i64>,
        price_yuan: Option<f64>,
    ) -> i64 {
        if platform == Platform::Douyin || platform == Platform::Kuaishou {
            diamond.unwrap_or(0).max(0)
        } else {
            ((price_yuan.unwrap_or(0.0)) * 10.0).round().max(0.0) as i64
        }
    }

    /// Speak a gift (tiering between `gift` and `gift_big`).
    pub fn voice_gift(
        &mut self,
        nick: &str,
        item: &str,
        num: i64,
        value: i64,
        uid: Option<&str>,
    ) -> Vec<Action> {
        if !self.read.gifts {
            return Vec::new();
        }
        let item = {
            let t = item.trim();
            if t.is_empty() {
                "礼物"
            } else {
                item
            }
        };
        let num = num.max(1);
        let count_txt = if num > 1 {
            if num <= 99 {
                format!(" x{num}")
            } else {
                " 一大波".to_string()
            }
        } else {
            String::new()
        };
        let mut big = self.read.gift_big_on_combo && num >= 2;
        let need = self.read.gift_big_min_diamond;
        if need > 0 && value >= need {
            big = true;
        }
        let pool = if big {
            let gb = self.template("gift_big");
            let nonempty = matches!(&gb, Value::Array(a) if a.iter().any(|x| x.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false)));
            if nonempty {
                Some(gb)
            } else {
                None
            }
        } else {
            None
        };
        let say_nick = self.speak_nick(nick);
        let phrase = Self::gift_phrase(item, num);
        let text = self.tpl(
            "gift",
            &[
                ("nick", say_nick.clone()),
                ("gift", phrase),
                ("item", item.to_string()),
                ("count", count_txt),
            ],
            "感谢 {nick} 送的 {item}{count}",
            pool,
            if nick.is_empty() { "?" } else { nick },
        );
        let extra = Self::extra(&[
            ("kind", json!("gift")),
            ("gift_item", json!(item)),
            ("gift_num", json!(num)),
            ("gift_value", json!(value)),
            ("say_nick", json!(say_nick)),
            ("nick", json!(nick)),
            ("uid", json!(uid)),
            ("content", json!(text)),
        ]);
        vec![self.speak(&text, "gift", "high", extra)]
    }

    fn flush_dy_key(&mut self, key: &str) -> Vec<Action> {
        let Some(ent) = self.dy.remove(key) else {
            return Vec::new();
        };
        self.record_gift(
            Platform::Douyin,
            &ent.name,
            ent.uid.as_deref(),
            &ent.item,
            ent.num,
            ent.value,
            ent.source_group.as_deref(),
        );
        let mut actions =
            self.voice_gift(&ent.name, &ent.item, ent.num, ent.value, ent.uid.as_deref());
        if let Some(group) = ent.source_group {
            for action in &mut actions {
                action.extra["gift_group"] = json!(group);
            }
        }
        actions
    }

    pub fn clear_douyin_combos(&mut self) {
        self.dy.clear();
        self.settlements.clear();
    }

    pub fn flush_douyin(&mut self, now: f64) -> Vec<Action> {
        let wait = self.combo_wait;
        let due: Vec<String> = self
            .dy
            .iter()
            .filter(|(_, e)| now - e.last >= wait)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for k in due {
            out.extend(self.flush_dy_key(&k));
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_gift(
        &mut self,
        platform: Platform,
        nick: &str,
        uid: Option<&str>,
        item: &str,
        num: i64,
        diamond: Option<i64>,
        price_yuan: Option<f64>,
        group_id: Option<&str>,
        repeat_end: i64,
        now: f64,
    ) -> Vec<Action> {
        let value = self.gift_value(platform, diamond, price_yuan);
        let need = self.read.vip_min_diamond;
        let vip_key = uid.unwrap_or(nick);
        self.vip.register(vip_key, value, need, now);
        if platform == Platform::Douyin {
            let gid = group_id
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    let who = uid.unwrap_or(nick);
                    format!("{who}|{item}")
                });
            let num = num.max(1);
            let flush = match self.dy.get_mut(&gid) {
                None => {
                    self.dy.insert(
                        gid.clone(),
                        DyAgg {
                            source_group: group_id.filter(|id| !id.is_empty()).map(str::to_owned),
                            name: nick.to_string(),
                            uid: uid.map(|s| s.to_string()),
                            item: item.to_string(),
                            num,
                            value,
                            last: now,
                        },
                    );
                    false
                }
                Some(ent) => {
                    ent.num = ent.num.max(num);
                    ent.value = ent.value.max(value);
                    if !nick.is_empty() {
                        ent.name = nick.to_string();
                    }
                    if uid.is_some() {
                        ent.uid = uid.map(|s| s.to_string());
                    }
                    if !item.is_empty() {
                        ent.item = item.to_string();
                    }
                    ent.last = now;
                    true
                }
            };
            if repeat_end == 1 {
                return self.flush_dy_key(&gid);
            }
            let _ = flush;
            Vec::new()
        } else {
            self.record_gift(platform, nick, uid, item, num, value, group_id);
            self.voice_gift(nick, item, num, value, uid)
        }
    }

    pub fn handle(&mut self, platform: Platform, event: &Event, now: f64) -> Vec<Action> {
        let plat = platform.as_str();
        match event {
            Event::Chat { nick, uid, content } => {
                if nick.is_empty() || content.is_empty() {
                    return Vec::new();
                }
                let drops: Vec<&String> = self
                    .read
                    .drop_words
                    .iter()
                    .filter(|w| !w.is_empty())
                    .collect();
                if drops.iter().any(|w| content.contains(w.as_str())) {
                    return Vec::new();
                }
                if self.blocked(nick, content) {
                    return Vec::new();
                }
                let who = uid.as_deref().unwrap_or(nick);
                let key = format!("chat|{plat}|{who}|{content}");
                if !self.dedupe.should_read(&key, now) {
                    return Vec::new();
                }
                let speak_nick = self.speak_nick(nick);
                let raw = self.template("comment");
                let picked = self.picker.pick("comment", &raw, "");
                let tpl = if picked.is_empty() {
                    "{content}".to_string()
                } else {
                    picked
                };
                let text = if !speak_nick.is_empty() {
                    let mut t = tpl
                        .replace("{nick}", &speak_nick)
                        .replace("{content}", content);
                    if self.read.announce_nick && tpl == "{content}" {
                        t = format!("{speak_nick}说{content}");
                    }
                    t
                } else {
                    content.clone()
                };
                let answer_only = !self.read.comments;
                let extra = Self::extra(&[
                    ("answer_only", json!(answer_only)),
                    ("nick", json!(speak_nick)),
                    ("uid", json!(uid)),
                    ("content", json!(content)),
                    ("platform", json!(plat)),
                ]);
                let vip_key = uid.as_deref().unwrap_or(nick);
                if self.read.vip_gifters && self.vip.is_vip(vip_key, now) {
                    vec![self.speak(&text, &format!("vip|comment|{plat}"), "vip", extra)]
                } else {
                    vec![self.speak(&text, &format!("comment|{plat}"), "high", extra)]
                }
            }
            Event::Gift {
                nick,
                uid,
                item,
                num,
                diamond,
                price_yuan,
                group_id,
                repeat_end,
                ..
            } => self.handle_gift(
                platform,
                nick,
                uid.as_deref(),
                item,
                *num,
                *diamond,
                *price_yuan,
                group_id.as_deref(),
                repeat_end.unwrap_or(0),
                now,
            ),
            Event::EnterRoom { nick, uid } => {
                let who = uid.as_deref().unwrap_or(nick);
                if !self.read.joins
                    || nick.is_empty()
                    || !self.dedupe.should_read(&format!("join|{plat}|{who}"), now)
                {
                    return Vec::new();
                }
                let text = self.tpl(
                    "join",
                    &[("nick", self.speak_nick(nick))],
                    "欢迎 {nick} 进入直播间",
                    None,
                    "",
                );
                let extra = Self::extra(&[("uid", json!(uid)), ("nick", json!(nick))]);
                vec![self.speak(&text, "join", "low", extra)]
            }
            Event::Follow { nick, uid } => {
                let who = uid.as_deref().unwrap_or(nick);
                if !self.read.follows
                    || nick.is_empty()
                    || !self
                        .dedupe
                        .should_read(&format!("follow|{plat}|{who}"), now)
                {
                    return Vec::new();
                }
                let text = self.tpl(
                    "follow",
                    &[("nick", self.speak_nick(nick))],
                    "感谢 {nick} 的关注",
                    None,
                    "",
                );
                let extra = Self::extra(&[("uid", json!(uid))]);
                vec![self.speak(&text, "follow", "high", extra)]
            }
            Event::Like { nick, uid, count } => {
                let who = uid.as_deref().unwrap_or(nick);
                if !self.read.likes
                    || nick.is_empty()
                    || !self.dedupe.should_read(&format!("like|{plat}|{who}"), now)
                {
                    return Vec::new();
                }
                let cnt = (*count).max(1);
                let text = self.tpl(
                    "like",
                    &[
                        ("nick", self.speak_nick(nick)),
                        ("count", format!(" x{cnt}")),
                    ],
                    "感谢 {nick} 的点赞",
                    None,
                    "",
                );
                let extra = Self::extra(&[("uid", json!(uid))]);
                vec![self.speak(&text, "like", "low", extra)]
            }
            Event::Subscribe {
                nick,
                uid,
                item,
                num,
            } => {
                if !self.read.guards || nick.is_empty() {
                    return Vec::new();
                }
                let who = uid.as_deref().unwrap_or(nick);
                let num = (*num).max(1);
                if !self
                    .dedupe
                    .should_read(&format!("guard|{plat}|{who}|{item}|{num}"), now)
                {
                    return Vec::new();
                }
                let item = if item.is_empty() { "大航海" } else { item };
                let text = self.tpl(
                    "guard",
                    &[
                        ("nick", self.speak_nick(nick)),
                        ("item", item.to_string()),
                        ("gift", item.to_string()),
                    ],
                    "感谢 {nick} 开通 {item}",
                    None,
                    nil_or_empty(nick),
                );
                let extra = Self::extra(&[("uid", json!(uid))]);
                vec![self.speak(&text, "guard", "high", extra)]
            }
            Event::SuperChat {
                nick, uid, content, ..
            } => {
                if !self.read.superchats || nick.is_empty() {
                    return Vec::new();
                }
                let content = clean_text(content, true);
                let text = self.tpl(
                    "superchat",
                    &[("nick", self.speak_nick(nick)), ("content", content)],
                    "感谢 {nick} 的醒目留言 {content}",
                    None,
                    "",
                );
                let extra = Self::extra(&[("uid", json!(uid))]);
                vec![self.speak(&text, "superchat", "high", extra)]
            }
            Event::EndLive => Vec::new(),
        }
    }

    pub fn debug(&self) -> bool {
        self.debug
    }

    /// Apply hot-reloaded read settings (keeps runtime state like dedupe/VIP).
    pub fn update_read(&mut self, read: ReadCfg) {
        self.combo_wait = (read.gift_combo_wait_ms as f64 / 1000.0).max(0.3);
        self.read = read;
    }

    /// Drop pending Douyin combo state (used when the room changes).
    pub fn clear_douyin(&mut self) {
        self.dy.clear();
        self.settlements.clear();
    }
}

fn nil_or_empty(s: &str) -> &str {
    if s.is_empty() {
        ""
    } else {
        s
    }
}

/// DH forward throttle: per-platform newest item, round-robin by `interval`.
pub struct DhThrottle {
    interval: f64,
    last: f64,
    pen: Vec<(String, String, String, Value)>,
}

impl DhThrottle {
    pub fn new(interval_secs: f64) -> Self {
        Self {
            interval: interval_secs,
            last: f64::NEG_INFINITY,
            pen: Vec::new(),
        }
    }
    pub fn enqueue(&mut self, platform: &str, text: &str, tag: &str, extra: Value) {
        if let Some(e) = self.pen.iter_mut().find(|e| e.0 == platform) {
            e.1 = text.to_string();
            e.2 = tag.to_string();
            e.3 = extra;
        } else {
            self.pen.push((
                platform.to_string(),
                text.to_string(),
                tag.to_string(),
                extra,
            ));
        }
    }
    pub fn is_empty(&self) -> bool {
        self.pen.is_empty()
    }
    pub fn set_interval(&mut self, secs: f64) {
        self.interval = secs;
    }
    pub fn clear_platform(&mut self, platform: &str) {
        self.pen.retain(|e| e.0 != platform);
    }
    pub fn next_ready(&mut self, now: f64) -> Option<Action> {
        if self.pen.is_empty() || now - self.last < self.interval {
            return None;
        }
        let (_, text, tag, extra) = self.pen.remove(0);
        self.last = now;
        Some(Action::new(text, tag, "normal", extra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gift(
        nick: &str,
        item: &str,
        num: i64,
        diamond: Option<i64>,
        price: Option<f64>,
        gid: Option<&str>,
        end: i64,
    ) -> Event {
        Event::Gift {
            nick: nick.into(),
            uid: None,
            item: item.into(),
            num,
            diamond,
            price_yuan: price,
            group_id: gid.map(|s| s.to_string()),
            repeat_end: Some(end),
            content: None,
        }
    }

    #[test]
    fn chat_basic_and_announce_nick() {
        let mut p = Policy::new(ReadCfg::default(), false);
        let a = p.handle(
            Platform::Douyin,
            &Event::Chat {
                nick: "阿糖不甜".into(),
                uid: None,
                content: "你好".into(),
            },
            0.0,
        );
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].text, "你好"); // default comment template is {content}
        assert_eq!(a[0].tag, "comment|抖音");
        assert_eq!(a[0].priority, "high");
        assert_eq!(a[0].extra["content"], "你好");
        assert_eq!(a[0].extra["nick"], "阿糖");

        let rc = ReadCfg {
            announce_nick: true,
            ..ReadCfg::default()
        };
        let mut p = Policy::new(rc, false);
        let a = p.handle(
            Platform::Douyin,
            &Event::Chat {
                nick: "阿糖不甜".into(),
                uid: None,
                content: "你好".into(),
            },
            0.0,
        );
        assert_eq!(a[0].text, "阿糖说你好");
    }

    #[test]
    fn filters_and_dedupe() {
        let mut p = Policy::new(ReadCfg::default(), false);
        // drop word
        assert!(p
            .handle(
                Platform::Douyin,
                &Event::Chat {
                    nick: "A".into(),
                    uid: None,
                    content: "我来倒立".into()
                },
                0.0
            )
            .is_empty());
        // block word (case-insensitive)
        let rc = ReadCfg {
            block_words: vec!["广告".into()],
            ..ReadCfg::default()
        };
        let mut p = Policy::new(rc, false);
        assert!(p
            .handle(
                Platform::Bilibili,
                &Event::Chat {
                    nick: "A".into(),
                    uid: None,
                    content: "这是广告".into()
                },
                0.0
            )
            .is_empty());
        // dedupe within window
        let mut p = Policy::new(ReadCfg::default(), false);
        let ev = Event::Chat {
            nick: "A".into(),
            uid: None,
            content: "hi".into(),
        };
        assert_eq!(p.handle(Platform::Douyin, &ev, 1.0).len(), 1);
        assert!(p.handle(Platform::Douyin, &ev, 2.0).is_empty());
        assert_eq!(p.handle(Platform::Douyin, &ev, 20.0).len(), 1);
    }

    #[test]
    fn vip_after_gift_priority() {
        let mut p = Policy::new(ReadCfg::default(), false);
        // gift registers VIP (default threshold 0)
        let _ = p.handle(
            Platform::Douyin,
            &gift("VIP", "花", 1, Some(5), None, None, 1),
            0.0,
        );
        let a = p.handle(
            Platform::Douyin,
            &Event::Chat {
                nick: "VIP".into(),
                uid: None,
                content: "hi".into(),
            },
            1.0,
        );
        assert_eq!(a[0].priority, "vip");
        assert_eq!(a[0].tag, "vip|comment|抖音");
    }

    #[test]
    fn gift_phrase_and_tiers() {
        assert_eq!(Policy::gift_phrase("小心心", 1), "小心心");
        assert_eq!(Policy::gift_phrase("小心心", 3), "3个小心心");
        assert_eq!(Policy::gift_phrase("小心心", 100), "一大堆小心心");
        let mut p = Policy::new(ReadCfg::default(), false);
        let a = p.voice_gift("A", "花", 2, 0, None);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].tag, "gift");
        assert_eq!(a[0].extra["gift_num"], 2);
        assert!(a[0].text.contains("花"));
    }

    #[test]
    fn douyin_combo_aggregates_until_repeat_end() {
        let mut p = Policy::new(ReadCfg::default(), false);
        let gid = Some("G1");
        assert!(p
            .handle(
                Platform::Douyin,
                &gift("A", "花", 1, Some(5), None, gid, 0),
                0.0
            )
            .is_empty());
        assert!(p
            .handle(
                Platform::Douyin,
                &gift("A", "花", 3, Some(5), None, gid, 0),
                0.1
            )
            .is_empty());
        let out = p.handle(
            Platform::Douyin,
            &gift("A", "花", 2, Some(5), None, gid, 1),
            0.2,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].extra["gift_num"], 3); // max count
    }

    #[test]
    fn douyin_combo_flush_on_timer() {
        let mut p = Policy::new(ReadCfg::default(), false);
        assert!(p
            .handle(
                Platform::Douyin,
                &gift("A", "花", 2, Some(5), None, Some("G"), 0),
                0.0
            )
            .is_empty());
        assert!(p.flush_douyin(1.0).is_empty()); // combo_wait 1.8 default
        assert_eq!(p.flush_douyin(2.0).len(), 1);
    }

    #[test]
    fn settled_gift_is_emitted_even_when_local_gift_tts_is_off() {
        let read = ReadCfg {
            gifts: false,
            ..Default::default()
        };
        let mut p = Policy::new(read, false);
        let gid = Some("G1");
        assert!(p
            .handle(
                Platform::Douyin,
                &gift("A", "花", 1, Some(5), None, gid, 0),
                0.0
            )
            .is_empty());
        assert!(p
            .handle(
                Platform::Douyin,
                &gift("A", "花", 3, Some(5), None, gid, 0),
                0.1
            )
            .is_empty());
        let out = p.handle(
            Platform::Douyin,
            &gift("A", "花", 2, Some(5), None, gid, 1),
            0.2,
        );
        assert!(out.is_empty());
        let settled = p.take_settlements();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].platform, Platform::Douyin);
        assert_eq!(settled[0].num, 3);
        assert_eq!(settled[0].group.as_deref(), Some("G1"));
        assert_eq!(settled[0].value, 5);
    }

    #[test]
    fn non_douyin_gift_settles_immediately() {
        let mut p = Policy::new(ReadCfg::default(), false);
        p.handle(
            Platform::Bilibili,
            &gift("B", "花", 2, None, Some(1.5), None, 0),
            0.0,
        );
        let settled = p.take_settlements();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].platform, Platform::Bilibili);
        assert_eq!(settled[0].num, 2);
        assert_eq!(settled[0].value, 15);
        assert!(p.take_settlements().is_empty());
    }

    #[test]
    fn gift_value_platforms() {
        let p = Policy::new(ReadCfg::default(), false);
        assert_eq!(p.gift_value(Platform::Douyin, Some(7), None), 7);
        assert_eq!(p.gift_value(Platform::Bilibili, None, Some(1.5)), 15);
        assert_eq!(p.gift_value(Platform::YouTube, None, Some(35.5)), 355);
    }

    #[test]
    fn dh_throttle_per_platform_latest_and_round_robin() {
        let mut d = DhThrottle::new(10.0);
        d.enqueue("抖音", "a1", "comment|抖音", Value::Null);
        d.enqueue("bilibili", "b1", "comment|bilibili", Value::Null);
        d.enqueue("抖音", "a2", "comment|抖音", Value::Null); // overwrites a1
        let first = d.next_ready(0.0).unwrap();
        assert_eq!(first.text, "a2");
        assert!(d.next_ready(1.0).is_none()); // interval not elapsed
        let second = d.next_ready(10.0).unwrap();
        assert_eq!(second.text, "b1");
    }
}
