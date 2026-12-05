//! Port of `tts_worker.py` deterministic core: the "keep newest comment per
//! platform, events in order" selection, the queue-full drop policy, and 16-bit
//! PCM WAV volume scaling. The bridge/SAPI/WinMM playback loop is layered on later.

pub mod worker;

pub use worker::Worker;

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub text: String,
    pub tag: String,
}

impl Item {
    pub fn new(text: impl Into<String>, tag: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tag: tag.into(),
        }
    }
    fn is_comment(&self) -> bool {
        self.tag.starts_with("comment")
    }
}

/// One newest item per platform tag, in first-appearance order (`_newest_per_platform`).
pub fn newest_per_platform(comments: &[Item]) -> Vec<Item> {
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Item> = HashMap::new();
    for c in comments {
        if !map.contains_key(&c.tag) {
            order.push(c.tag.clone());
        }
        map.insert(c.tag.clone(), c.clone());
    }
    order.into_iter().filter_map(|t| map.remove(&t)).collect()
}

/// `pick_high`: returns (chosen, requeue). Events (non-`comment|`) keep order;
/// comments keep only the newest per platform when `latest_only`.
pub fn pick_high(drained: Vec<Item>, latest_only: bool) -> (Option<Item>, Vec<Item>) {
    if drained.is_empty() {
        return (None, Vec::new());
    }
    if drained.len() == 1 || !latest_only {
        let mut it = drained.into_iter();
        let pick = it.next();
        return (pick, it.collect());
    }
    let events: Vec<Item> = drained
        .iter()
        .filter(|d| !d.is_comment())
        .cloned()
        .collect();
    let comments: Vec<Item> = drained.iter().filter(|d| d.is_comment()).cloned().collect();
    let keepped = newest_per_platform(&comments);
    if !events.is_empty() {
        let mut it = events.into_iter();
        let pick = it.next();
        let mut rest: Vec<Item> = it.collect();
        rest.extend(keepped);
        (pick, rest)
    } else if !keepped.is_empty() {
        let mut it = keepped.into_iter();
        let pick = it.next();
        (pick, it.collect())
    } else {
        (drained.last().cloned(), Vec::new())
    }
}

/// `_drop_one_comment`: drop one old comment (same platform preferred) from the
/// drained high-queue items. Returns (survivors, dropped?).
pub fn drop_one_comment(drained: Vec<Item>, incoming_tag: &str) -> (Vec<Item>, bool) {
    let comments: Vec<&Item> = drained.iter().filter(|i| i.is_comment()).collect();
    if comments.is_empty() {
        return (drained, false);
    }
    let victim = comments
        .iter()
        .find(|i| i.tag == incoming_tag)
        .map(|i| (*i).clone())
        .unwrap_or_else(|| comments[0].clone());
    let mut out = Vec::with_capacity(drained.len());
    let mut dropped = false;
    for it in drained {
        if !dropped && it == victim {
            dropped = true;
            continue;
        }
        out.push(it);
    }
    (out, dropped)
}

/// Bounded FIFO with the drain/requeue pattern the worker uses.
pub struct BoundedQueue {
    inner: Mutex<VecDeque<Item>>,
    cap: usize,
}

impl BoundedQueue {
    pub fn new(cap: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
            cap: cap.max(1),
        }
    }
    pub fn push(&self, item: Item) -> Result<(), Item> {
        let mut q = self.inner.lock().unwrap();
        if q.len() >= self.cap {
            Err(item)
        } else {
            q.push_back(item);
            Ok(())
        }
    }
    pub fn pop(&self) -> Option<Item> {
        self.inner.lock().unwrap().pop_front()
    }
    pub fn drain_all(&self) -> Vec<Item> {
        let mut q = self.inner.lock().unwrap();
        q.drain(..).collect()
    }
    pub fn requeue(&self, items: Vec<Item>) {
        let mut q = self.inner.lock().unwrap();
        for it in items {
            if q.len() >= self.cap {
                break;
            }
            q.push_back(it);
        }
    }
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Scale a 16-bit PCM WAV in place (only sample width 2; others returned unchanged).
pub fn scale_wav(data: &[u8], factor: f64) -> Vec<u8> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return data.to_vec();
    }
    let mut off = 12usize;
    let mut sampwidth = 0usize;
    let mut data_range: Option<(usize, usize)> = None;
    while off + 8 <= data.len() {
        let id = &data[off..off + 4];
        let size = u32::from_le_bytes([data[off + 4], data[off + 5], data[off + 6], data[off + 7]])
            as usize;
        let body = off + 8;
        if body + size > data.len() {
            break;
        }
        if id == b"fmt " && size >= 16 {
            let bits = u16::from_le_bytes([data[body + 14], data[body + 15]]);
            sampwidth = (bits / 8) as usize;
        } else if id == b"data" {
            data_range = Some((body, body + size));
            break;
        }
        off = body + size + (size & 1);
    }
    let (start, end) = match data_range {
        Some(r) => r,
        None => return data.to_vec(),
    };
    if sampwidth != 2 {
        return data.to_vec();
    }
    let mut out = data.to_vec();
    let mut i = start;
    while i + 1 < end {
        let s = i16::from_le_bytes([data[i], data[i + 1]]) as f64;
        let scaled = ((s * factor) as i32).clamp(-32768, 32767) as i16;
        let b = scaled.to_le_bytes();
        out[i] = b[0];
        out[i + 1] = b[1];
        i += 2;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(text: &str, tag: &str) -> Item {
        Item::new(text, tag)
    }

    #[test]
    fn newest_per_platform_keeps_first_order_latest_value() {
        let items = vec![
            it("a1", "comment|抖音"),
            it("b1", "comment|bilibili"),
            it("a2", "comment|抖音"),
        ];
        let out = newest_per_platform(&items);
        assert_eq!(
            out,
            vec![it("a2", "comment|抖音"), it("b1", "comment|bilibili")]
        );
    }

    #[test]
    fn pick_high_events_first_then_latest_comments() {
        // event first, then newest per platform
        let drained = vec![
            it("old douyin", "comment|抖音"),
            it("gift", "gift"),
            it("new douyin", "comment|抖音"),
            it("bili", "comment|bilibili"),
        ];
        let (pick, requeue) = pick_high(drained, true);
        assert_eq!(pick, Some(it("gift", "gift")));
        // remaining: newest douyin + bili (order: event list empty after; keepped appended)
        assert!(requeue.contains(&it("new douyin", "comment|抖音")));
        assert!(requeue.contains(&it("bili", "comment|bilibili")));
        assert!(!requeue.contains(&it("old douyin", "comment|抖音")));
    }

    #[test]
    fn pick_high_single_and_latest_only_off() {
        let one = vec![it("x", "comment|抖音")];
        assert_eq!(
            pick_high(one, true),
            (Some(it("x", "comment|抖音")), vec![])
        );
        let two = vec![it("a", "comment|抖音"), it("b", "comment|抖音")];
        let (pick, rest) = pick_high(two, false);
        assert_eq!(pick, Some(it("a", "comment|抖音")));
        assert_eq!(rest, vec![it("b", "comment|抖音")]);
    }

    #[test]
    fn drop_one_prefers_same_platform() {
        let drained = vec![
            it("dy", "comment|抖音"),
            it("bl", "comment|bilibili"),
            it("gift", "gift"),
        ];
        let (out, dropped) = drop_one_comment(drained, "comment|bilibili");
        assert!(dropped);
        assert!(!out.contains(&it("bl", "comment|bilibili")));
        assert!(out.contains(&it("dy", "comment|抖音")));
        assert!(out.contains(&it("gift", "gift")));
        // no comments -> nothing dropped
        let (out2, dropped2) = drop_one_comment(vec![it("g", "gift")], "comment|抖音");
        assert!(!dropped2);
        assert_eq!(out2, vec![it("g", "gift")]);
    }

    #[test]
    fn bounded_queue_capacity() {
        let q = BoundedQueue::new(2);
        assert!(q.push(it("a", "t")).is_ok());
        assert!(q.push(it("b", "t")).is_ok());
        assert_eq!(q.push(it("c", "t")), Err(it("c", "t")));
        assert_eq!(q.pop(), Some(it("a", "t")));
        q.requeue(vec![it("x", "t"), it("y", "t")]);
        assert_eq!(q.drain_all(), vec![it("b", "t"), it("x", "t")]);
    }

    fn build_wav(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes()); // PCM
        v.extend_from_slice(&1u16.to_le_bytes()); // mono
        v.extend_from_slice(&8000u32.to_le_bytes());
        v.extend_from_slice(&16000u32.to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    fn samples_of(wav: &[u8]) -> Vec<i16> {
        // data is the last chunk here
        let mut i = 12;
        while i + 8 <= wav.len() {
            let id = &wav[i..i + 4];
            let size =
                u32::from_le_bytes([wav[i + 4], wav[i + 5], wav[i + 6], wav[i + 7]]) as usize;
            if id == b"data" {
                let body = i + 8;
                return wav[body..body + size]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                    .collect();
            }
            i += 8 + size + (size & 1);
        }
        vec![]
    }

    #[test]
    fn wav_scaling_half() {
        let wav = build_wav(&[1000, -2000, 32767, -32768]);
        let out = scale_wav(&wav, 0.5);
        assert_eq!(samples_of(&out), vec![500, -1000, 16383, -16384]);
        // non-WAV is returned as-is
        assert_eq!(scale_wav(b"nope", 0.5), b"nope".to_vec());
    }
}
