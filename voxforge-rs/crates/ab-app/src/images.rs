//! EPUB 이미지(그림 속 수식·행렬) → 읽을 문장. 소형 로컬 VLM(llama-server + mmproj)을 사용한다.
//! **VLM 출력은 신뢰하지 않는다**: 서로 다른 온도로 2회 추론해 숫자열이 일치할 때만 채택하고, 채택/기각 모두 `image_notes.json`에 남겨 검수할 수 있게 한다.
//! (실측: Qwen3.5-4B는 `1×3 행렬`을 `2×3`으로 잘못 읽거나 없는 숫자를 지어내므로 단일 추론 결과를 그대로 낭독하면 위험하다.)

use crate::llm_client::http_request;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::time::Duration;

#[async_trait]
pub trait ImageDescriber: Send + Sync {
    /// `Ok(None)` = 읽을 내용 없음/신뢰 불가(건너뜀). `Ok(Some(text))` = 낭독할 한국어 문장.
    async fn describe(&self, bytes: &[u8], mime: &str) -> Result<Option<String>>;
}

pub fn image_dims(d: &[u8]) -> Option<(u32, u32)> {
    if d.len() >= 24 && &d[1..4] == b"PNG" {
        return Some((u32::from_be_bytes(d[16..20].try_into().ok()?), u32::from_be_bytes(d[20..24].try_into().ok()?)));
    }
    if d.len() > 4 && d[0] == 0xFF && d[1] == 0xD8 {
        let mut i = 2;
        while i + 9 < d.len() {
            if d[i] != 0xFF {
                return None;
            }
            let m = d[i + 1];
            if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
                return Some((u16::from_be_bytes([d[i + 7], d[i + 8]]) as u32, u16::from_be_bytes([d[i + 5], d[i + 6]]) as u32));
            }
            i += 2 + u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        }
    }
    None
}

pub fn mime_of(path: &str) -> &'static str {
    if path.to_lowercase().ends_with(".png") { "image/png" } else { "image/jpeg" }
}

/// 아이콘/장식으로 보이는 작은 이미지는 VLM에 보내지 않는다.
pub fn worth_describing(bytes: &[u8]) -> bool {
    image_dims(bytes).is_some_and(|(w, h)| w as u64 * h as u64 >= 15_000 && w >= 120 && h >= 50)
}

pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        o.push(T[(n >> 18) as usize & 63] as char);
        o.push(T[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        o.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    o
}

/// 글자 바이그램 자카드 유사도(공백·구두점 무시). 두 번의 VLM 추론이 같은 내용을 읽었는지 판단한다.
pub fn text_similarity(a: &str, b: &str) -> f32 {
    let grams = |s: &str| -> std::collections::HashSet<(char, char)> {
        let v: Vec<char> = s.chars().filter(|c| c.is_alphanumeric()).collect();
        v.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (x, y) = (grams(a), grams(b));
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    x.intersection(&y).count() as f32 / x.union(&y).count() as f32
}

pub fn digit_sequence(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() { cur.push(c) } else if !cur.is_empty() { out.push(std::mem::take(&mut cur)) }
    }
    if !cur.is_empty() { out.push(cur) }
    out
}

pub const VLM_PROMPT: &str = "이 이미지는 수학 교양서의 그림입니다. 그림 속의 글자와 수식을 소리 내어 읽을 때의 한국어 문장 한 줄로 적으세요. 분수는 'B 분의 A', 등호는 '는' 또는 '같다'로, 행렬은 'N행 M열 행렬, 첫째 행 ..., 둘째 행 ...' 처럼 읽습니다. 물음표는 '물음표'로 읽습니다. 글자가 없는 단순 일러스트이면 '없음'만 출력하세요. 설명이나 해석 없이 읽을 문장만 출력합니다.";

pub struct LlamaVlDescriber {
    pub port: u16,
}

impl LlamaVlDescriber {
    fn ask(&self, bytes: &[u8], mime: &str, temp: f32) -> Result<String> {
        let body = serde_json::json!({
            "messages": [{"role":"user","content":[
                {"type":"image_url","image_url":{"url": format!("data:{mime};base64,{}", b64(bytes))}},
                {"type":"text","text": VLM_PROMPT}]}],
            "temperature": temp, "max_tokens": 300, "chat_template_kwargs": {"enable_thinking": false}
        });
        let (code, resp) = http_request(self.port, "POST", "/v1/chat/completions", Some(&body.to_string()), Duration::from_secs(600))?;
        if code != 200 {
            return Err(anyhow!("VLM HTTP {code}"));
        }
        let v: serde_json::Value = serde_json::from_str(&resp)?;
        Ok(v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string())
    }
}

#[async_trait]
impl ImageDescriber for LlamaVlDescriber {
    async fn describe(&self, bytes: &[u8], mime: &str) -> Result<Option<String>> {
        let (me, b, m) = (LlamaVlDescriber { port: self.port }, bytes.to_vec(), mime.to_string());
        tokio::task::spawn_blocking(move || -> Result<Option<String>> {
            let a = me.ask(&b, &m, 0.1)?;
            if a.is_empty() || a.contains("없음") && a.chars().count() < 6 {
                return Ok(None);
            }
            let c = me.ask(&b, &m, 0.7)?;
            Ok(if digit_sequence(&a) == digit_sequence(&c) && text_similarity(&a, &c) >= 0.7 { Some(a) } else { None })
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_matches_reference_and_digits_compare() {
        assert_eq!(b64(b"Man"), "TWFu");
        assert_eq!(b64(b"Ma"), "TWE=");
        assert_eq!(b64(b"M"), "TQ==");
        assert_eq!(digit_sequence("1행 3열, -3 2"), ["1", "3", "3", "2"]);
        assert_ne!(digit_sequence("2×3"), digit_sequence("1×3"));
        assert!(text_similarity("미분은 출력 변화", "미분은 출력 변화") > 0.99);
        assert!(text_similarity("미분은 출력 변화", "행렬의 곱셈 규칙") < 0.2);
    }
    #[test]
    fn png_dims_and_size_filter() {
        let mut png = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend(300u32.to_be_bytes());
        png.extend(100u32.to_be_bytes());
        assert_eq!(image_dims(&png), Some((300, 100)));
        assert!(worth_describing(&png));
        let mut small = png.clone();
        small[16..20].copy_from_slice(&40u32.to_be_bytes());
        assert!(!worth_describing(&small));
    }
}
