pub fn korean_sino_number(n: u64) -> String {
    if n == 0 { return "영".into(); }
    let digits = ["", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
    let units = ["", "십", "백", "천"];
    let big_units = ["", "만", "억", "조", "경"];
    let mut num = n;
    let mut parts = Vec::new();
    let mut big_idx = 0usize;

    while num > 0 {
        let chunk = (num % 10_000) as usize;
        if chunk > 0 {
            let mut s = String::new();
            let d = [chunk / 1000, (chunk % 1000) / 100, (chunk % 100) / 10, chunk % 10];
            for i in 0..4 {
                if d[i] == 0 { continue; }
                let u_idx = 3 - i;
                // v1.1: 10000 → "만"(원안은 "일만"). 만 단위 덩어리가 정확히 1일 때 "일" 생략.
                if d[i] == 1 && (u_idx > 0 || (big_idx == 1 && chunk == 1)) {
                    s.push_str(units[u_idx]);
                } else {
                    s.push_str(digits[d[i]]);
                    s.push_str(units[u_idx]);
                }
            }
            if big_idx < big_units.len() {
                s.push_str(big_units[big_idx]);
            }
            parts.push(s);
        }
        num /= 10_000;
        big_idx += 1;
    }
    parts.reverse();
    parts.join(" ")
}

pub fn expand_math_compound_token(tok: &str) -> String {
    match tok {
        "sin" | r"\sin" => return "사인".into(),
        "cos" | r"\cos" => return "코사인".into(),
        "tan" | r"\tan" => return "탄젠트".into(),
        "log" | r"\log" => return "로그".into(),
        "ln"  | r"\ln"  => return "자연로그".into(),
        _ => {}
    }
    if let Some((int_p, frac_p)) = tok.split_once('.') {
        if let Ok(iv) = int_p.parse::<u64>() {
            if !frac_p.is_empty() && frac_p.chars().all(|c| c.is_ascii_digit()) {
                let frac_kor: Vec<&str> = frac_p.chars().map(|c| match c {
                    '0' => "영", '1' => "일", '2' => "이", '3' => "삼", '4' => "사",
                    '5' => "오", '6' => "육", '7' => "칠", '8' => "팔", '9' => "구",
                    _ => "",
                }).collect();
                return format!("{} 점 {}", korean_sino_number(iv), frac_kor.join(" "));
            }
        }
    }
    if let Ok(iv) = tok.parse::<u64>() {
        return korean_sino_number(iv);
    }
    // "2x", "15y" 계수 분리
    let split_pos = tok.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
    if split_pos > 0 && split_pos < tok.len() {
        if let Ok(iv) = tok[..split_pos].parse::<u64>() {
            let var_part = &tok[split_pos..];
            return format!("{} {}", korean_sino_number(iv), var_part);
        }
    }
    tok.to_string()
}
