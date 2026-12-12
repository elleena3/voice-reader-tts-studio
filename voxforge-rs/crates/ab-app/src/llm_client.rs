//! Phase 1 LLM 클라이언트: 로컬 `llama-server`(OpenAI 호환) 사이드카를 가드 프로세스로 띄우고 HTTP/1.1로 호출한다.
//! 외부 HTTP 크레이트 없이 std `TcpStream`만 사용(루프백 전용, Content-Length 응답 / chunked 응답 모두 처리).

use ab_core::process_guard::{spawn_guarded, GuardedChild};
use ab_parser::llm_analyzer::*;
use anyhow::{anyhow, bail, Context, Result};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct LlmServer {
    pub port: u16,
    pub n_ctx: u32,
    child: Option<GuardedChild>,
}

impl LlmServer {
    /// 이미 떠 있는 서버에 붙는다(테스트·수동 운영용). 프로세스를 소유하지 않으므로 종료하지 않는다.
    pub fn attach(port: u16, n_ctx: u32) -> Self {
        Self { port, n_ctx, child: None }
    }

    /// 사이드카 기동. 명세: n_ctx ≤ 8192, KV 캐시 q8_0, 스레드 = max(2, cores-2).
    pub fn spawn(server_bin: &Path, gguf: &Path, port: u16, n_ctx: u32, threads: usize) -> Result<Self> {
        if n_ctx > 8192 {
            bail!("n_ctx={n_ctx}: 명세상 상한은 8192");
        }
        let mut cmd = { use ab_core::proc::Quiet; Command::new(server_bin).quiet() };
        cmd.arg("-m").arg(gguf).args(["-c", &n_ctx.to_string(), "-ctk", "q8_0", "-ctv", "q8_0", "-t", &threads.to_string(), "--port", &port.to_string(), "--host", "127.0.0.1"]);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(dir) = server_bin.parent() {
            cmd.env("LD_LIBRARY_PATH", dir);
        }
        let child = spawn_guarded(cmd).context("llama-server 기동 실패")?;
        let me = Self { port, n_ctx, child: Some(child) };
        me.wait_ready(Duration::from_secs(180))?;
        Ok(me)
    }

    fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let t0 = Instant::now();
        while t0.elapsed() < timeout {
            if let Ok((200, body)) = http_request(self.port, "GET", "/health", None, Duration::from_secs(3)) {
                if body.contains("\"ok\"") {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        bail!("llama-server가 {timeout:?} 안에 준비되지 않음")
    }

    pub fn shutdown(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.terminate_and_wait();
        }
    }

    /// 번호 붙은 조각에 화자/감정 라벨을 받는다(원문은 코드가 분할하므로 LLM이 원문을 다시 쓰지 않는다). 실패는 1회 재시도 후 `Err`.
    pub fn label_segments(&self, registry_json: &str, segments: &[Segment], history_hint: &str) -> Result<LabelResponse> {
        let system = build_label_prompt(registry_json);
        let list = segments.iter().enumerate().map(|(i, s)| format!("{i}. [{}] {}", if s.is_quote { "대사" } else { "지문" }, s.text)).collect::<Vec<_>>().join("\n");
        let user = if history_hint.is_empty() { list } else { format!("[직전 문맥(참고용)]\n{history_hint}\n[라벨링 대상 조각]\n{list}") };
        let chars: usize = segments.iter().map(|s| s.text.chars().count()).sum();
        let body = serde_json::json!({
            "messages": [{"role":"system","content":system},{"role":"user","content":user}],
            "response_format": {"type":"json_object"},
            "temperature": 0.1,
            "max_tokens": ((segments.len() * 40 + 400).max(chars / 2)).clamp(256, 4096),
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let mut last = anyhow!("미실행");
        for _ in 0..2 {
            match http_request(self.port, "POST", "/v1/chat/completions", Some(&body.to_string()), Duration::from_secs(1200)) {
                Ok((200, resp)) => {
                    let v: serde_json::Value = serde_json::from_str(&resp)?;
                    match parse_label_json(v["choices"][0]["message"]["content"].as_str().unwrap_or("")) {
                        Ok(r) => return Ok(r),
                        Err(e) => last = anyhow!("라벨 JSON 파싱 실패: {e}"),
                    }
                }
                Ok((code, resp)) => last = anyhow!("HTTP {code}: {}", resp.chars().take(200).collect::<String>()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

impl Drop for LlmServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 최소 HTTP/1.1 클라이언트(루프백 전용). 반환: (상태코드, 본문).
pub fn http_request(port: u16, method: &str, path: &str, body: Option<&str>, timeout: Duration) -> Result<(u16, String)> {
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(3))?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let b = body.unwrap_or("");
    let req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}", b.len());
    s.write_all(req.as_bytes())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    parse_http_response(&raw)
}

pub fn parse_http_response(raw: &[u8]) -> Result<(u16, String)> {
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("HTTP 헤더 종료를 찾지 못함"))?;
    let head = String::from_utf8_lossy(&raw[..sep]).to_string();
    let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| anyhow!("상태 줄 파싱 실패"))?;
    let rest = &raw[sep + 4..];
    let chunked = head.to_lowercase().contains("transfer-encoding: chunked");
    let body = if chunked { dechunk(rest)? } else { rest.to_vec() };
    Ok((code, String::from_utf8_lossy(&body).to_string()))
}

fn dechunk(mut d: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = d.windows(2).position(|w| w == b"\r\n").ok_or_else(|| anyhow!("chunk 크기 줄 없음"))?;
        let size = usize::from_str_radix(std::str::from_utf8(&d[..eol])?.split(';').next().unwrap_or("").trim(), 16)?;
        d = &d[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if d.len() < size + 2 {
            bail!("chunk 본문 잘림");
        }
        out.extend_from_slice(&d[..size]);
        d = &d[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_chunked_responses() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(parse_http_response(plain).unwrap(), (200, "{}".into()));
        let chunked = "HTTP/1.1 503 X\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n한\r\n0\r\n\r\n";
        // "한"은 UTF-8 3바이트
        assert_eq!(parse_http_response(chunked.as_bytes()).unwrap(), (503, "한".into()));
        assert!(parse_http_response(b"garbage").is_err());
    }

    #[test]
    fn rejects_oversized_context() {
        assert!(LlmServer::spawn(Path::new("/nonexistent"), Path::new("x"), 1, 16384, 2).is_err());
    }
}

#[cfg(test)]
mod live {
    use super::*;
    /// 수동 실행: `VOXFORGE_LIVE_PORT=18080 cargo test -p ab-app live_phase1 -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_phase1() {
        let port: u16 = std::env::var("VOXFORGE_LIVE_PORT").unwrap().parse().unwrap();
        let llm = LlmServer::attach(port, 4096);
        let src = "김 대리는 10시 10분까지 3명이 모여야 한다고 말했다. \"철수야, 서둘러!\" 영희가 소리쳤다. 철수는 조용히 고개를 끄덕였다.";
        let segs = segment_text(src);
        let r = assemble_response(&segs, &llm.label_segments("[]", &segs, "").unwrap());
        for u in &r.utterances { println!("{} | {:.2} | {}", u.speaker_id, u.speaker_confidence, u.display_text); }
        println!("updates: {}", r.character_updates.len());
    }
}
