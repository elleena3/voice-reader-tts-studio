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

/// 고유어 수사(관형형, 단위 앞): 1~99. 100 이상/소수는 `None`(한자어로 읽는다).
pub fn native_korean_before_counter(n: u64) -> Option<String> {
    if n == 0 || n > 99 {
        return None;
    }
    let tens = ["", "열", "스물", "서른", "마흔", "쉰", "예순", "일흔", "여든", "아흔"];
    let ones = ["", "한", "두", "세", "네", "다섯", "여섯", "일곱", "여덟", "아홉"];
    let (t, o) = ((n / 10) as usize, (n % 10) as usize);
    if n == 20 {
        return Some("스무".into());
    }
    Some(format!("{}{}", tens[t], ones[o]))
}

/// 일반 본문 속 아라비아 숫자를 한국어로 읽는다. 고유어 단위(개·명·시·번·스푼 …) 앞은 고유어 수사, 그 외(분·행·열·배·%·단위 없음)는 한자어 수사.
/// 예: `5스푼`→`다섯 스푼`, `2행`→`이 행`, `12시 10분`→`열두 시 십 분`, `8이라고`→`팔이라고`, `1,000원`→`천 원`.
pub fn normalize_plain_numbers_ko(text: &str) -> String {
    use once_cell::sync::Lazy;
    use regex::Regex;
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(\d{1,3}(?:,\d{3})+|\d+)(\.\d+)?(\s?)(%|퍼센트|개월|시간|번째|번|개|명|마리|조각|컵|스푼|잔|병|권|송이|그루|살|가지|대|켤레|채|곳|통|시|분|초|행|열|배|년|월|일|원|점|도|층|호|장|쪽|페이지)?").unwrap()
    });
    const NATIVE: &[&str] = &["시간", "번째", "번", "개", "명", "마리", "조각", "컵", "스푼", "잔", "병", "권", "송이", "그루", "살", "가지", "대", "켤레", "채", "곳", "통", "시"];
    // 행렬 크기 `2×3` → "이 바이 삼"
    static RE_BY: Lazy<Regex> = Lazy::new(|| Regex::new(r"(\d)\s*[×x]\s*(\d)").unwrap());
    let text = RE_BY.replace_all(text, "$1 바이 $2");
    RE.replace_all(&text, |c: &regex::Captures| {
        let int: u64 = c[1].replace(',', "").parse().unwrap_or(0);
        let unit = c.get(4).map(|m| m.as_str());
        if let Some(frac) = c.get(2) {
            let digits: String = frac.as_str()[1..].chars().map(|d| ["영", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"][d.to_digit(10).unwrap() as usize]).collect();
            let u = unit.map(|u| if u == "%" { " 퍼센트".to_string() } else { format!(" {u}") }).unwrap_or_default();
            return format!("{} 점 {}{}", korean_sino_number(int), digits, u);
        }
        match unit {
            Some("%") => format!("{} 퍼센트", korean_sino_number(int)),
            Some(u) if NATIVE.contains(&u) => match native_korean_before_counter(int) {
                Some(n) => format!("{n} {u}"),
                None => format!("{} {u}", korean_sino_number(int)),
            },
            Some(u) => format!("{} {u}", korean_sino_number(int)),
            None => format!("{}{}", korean_sino_number(int), &c[3]),
        }
    })
    .to_string()
}

#[cfg(test)]
mod plain_number_tests {
    use super::*;
    #[test]
    fn native_counters_sino_units_and_particles() {
        let f = normalize_plain_numbers_ko;
        assert_eq!(f("시리얼 5스푼, 달걀 2개, 베이컨 4조각, 오렌지주스 1컵"), "시리얼 다섯 스푼, 달걀 두 개, 베이컨 네 조각, 오렌지주스 한 컵");
        assert_eq!(f("2행 3열의 행렬"), "이 행 삼 열의 행렬");
        assert_eq!(f("12시 10분"), "열두 시 십 분");
        assert_eq!(f("똥의 묽기는 8이라고"), "똥의 묽기는 팔이라고");
        assert_eq!(f("1,000원 20명 3.5%"), "천 원 스무 명 삼 점 오 퍼센트");
        assert_eq!(f("2×3 행렬과 3x2"), "이 바이 삼 행렬과 삼 바이 이");
        assert_eq!(f("3개월 2시간 100개"), "삼 개월 두 시간 백 개");
    }
}
