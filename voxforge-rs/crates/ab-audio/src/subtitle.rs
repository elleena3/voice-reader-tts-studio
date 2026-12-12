//! SRT / LRC 자막 생성. 입력은 (시작 ms, 끝 ms, 표시 텍스트=display_text).

#[derive(Debug, Clone)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

fn srt_ts(ms: u64) -> String {
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

pub fn to_srt(cues: &[Cue]) -> String {
    let mut s = String::new();
    for (i, c) in cues.iter().enumerate() {
        s.push_str(&format!("{}\n{} --> {}\n{}\n\n", i + 1, srt_ts(c.start_ms), srt_ts(c.end_ms), c.text.replace('\n', " ")));
    }
    s
}

pub fn to_lrc(cues: &[Cue]) -> String {
    let mut s = String::new();
    for c in cues {
        s.push_str(&format!("[{:02}:{:02}.{:02}]{}\n", c.start_ms / 60_000, (c.start_ms / 1000) % 60, (c.start_ms % 1000) / 10, c.text.replace('\n', " ")));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        let cues = vec![Cue { start_ms: 0, end_ms: 1500, text: "안녕".into() }, Cue { start_ms: 3_725_042, end_ms: 3_730_000, text: "끝".into() }];
        let srt = to_srt(&cues);
        assert!(srt.contains("00:00:00,000 --> 00:00:01,500"));
        assert!(srt.contains("01:02:05,042 --> 01:02:10,000"));
        assert_eq!(to_lrc(&cues).lines().nth(1).unwrap(), "[62:05.04]끝");
    }
}
