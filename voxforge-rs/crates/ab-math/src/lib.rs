pub mod number_ko;

use ab_core::models::MathVerbosity;
use once_cell::sync::Lazy;
use regex::Regex;

pub fn has_batchim(s: &str) -> bool {
    let last_hangul = s.chars().rev().find(|&c| ('\u{AC00}'..='\u{D7A3}').contains(&c));
    match last_hangul {
        Some(ch) => !((ch as u32) - 0xAC00).is_multiple_of(28),
        None => false,
    }
}

/// 받침이 `ㄹ`인가 (으로/로 판정용)
fn ends_with_rieul(s: &str) -> bool {
    s.chars()
        .rev()
        .find(|&c| ('\u{AC00}'..='\u{D7A3}').contains(&c))
        .is_some_and(|ch| ((ch as u32) - 0xAC00) % 28 == 8)
}

/// 조사 뒤에 붙을 수 있는 접미(은/는 + 도, 에서 …). 이 목록 밖이면 조사로 보지 않는다.
const PARTICLE_TAILS: [&str; 9] = ["", "도", "만", "서", "의", "까지", "부터", "에", "에서"];

/// v1.1: 원안은 후행 단어의 첫 글자만 보고 교체해 `$k$이다` → `케이가다`, `$n$은행` 같은 오교정이 났다.
/// 이제 "조사 + 허용 접미"로 정확히 구성된 경우에만 교정한다. `으로/로`도 지원한다(ㄹ받침 예외).
pub fn fix_korean_postposition(spoken_math: &str, trailing_word: &str) -> String {
    let batchim = has_batchim(spoken_math);
    for (with_b, without_b) in [("은", "는"), ("이", "가"), ("을", "를"), ("과", "와")] {
        for particle in [with_b, without_b] {
            if let Some(rest) = trailing_word.strip_prefix(particle) {
                if PARTICLE_TAILS.contains(&rest) {
                    return format!("{}{}", if batchim { with_b } else { without_b }, rest);
                }
            }
        }
    }
    for particle in ["으로", "로"] {
        if let Some(rest) = trailing_word.strip_prefix(particle) {
            if PARTICLE_TAILS.contains(&rest) {
                let use_eu = batchim && !ends_with_rieul(spoken_math);
                return format!("{}{}", if use_eu { "으로" } else { "로" }, rest);
            }
        }
    }
    trailing_word.to_string()
}

pub fn latex_to_korean(latex: &str, verbosity: MathVerbosity) -> String {
    let clean = latex.trim();
    if matches!(verbosity, MathVerbosity::Summary) && estimate_complexity(clean) >= 12 {
        return "복잡한 수식이 이어집니다.".to_string();
    }
    let mut out = replace_fractions_recursive(clean);

    static RE_INT: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\int_\{([^}]+)\}\^\{([^}]+)\}").unwrap());
    out = RE_INT.replace_all(&out, "인테그랄 $1 에서 $2 까지 ").to_string();

    static RE_LIM: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\lim_\{([^}]+)\\to\s*([^}]+)\}").unwrap());
    out = RE_LIM.replace_all(&out, "리미트 $1 이 $2 로 갈 때 ").to_string();

    static RE_SQRT: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\sqrt\{([^}]+)\}").unwrap());
    out = RE_SQRT.replace_all(&out, "루트 $1 ").to_string();

    static RE_POW_BRACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\^\{([^}]+)\}").unwrap());
    out = RE_POW_BRACE.replace_all(&out, |caps: &regex::Captures| match caps[1].trim() {
        "2" => " 제곱".into(),
        "3" => " 세제곱".into(),
        other => format!(" 의 {} 제곱", other),
    }).to_string();

    static RE_POW_SIMPLE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\^([0-9a-zA-Z])").unwrap());
    out = RE_POW_SIMPLE.replace_all(&out, |caps: &regex::Captures| match &caps[1] {
        "2" => " 제곱".into(),
        "3" => " 세제곱".into(),
        other => format!(" 의 {} 제곱", other),
    }).to_string();

    for (k, v) in [
        (r"\pi", " 파이 "), ("π", " 파이 "), (r"\alpha", " 알파 "), ("α", " 알파 "),
        (r"\beta", " 베타 "), ("β", " 베타 "), (r"\theta", " 세타 "), ("θ", " 세타 "),
        (r"\Delta", " 델타 "), ("Δ", " 델타 "), (r"\infty", " 무한대 "), ("∞", " 무한대 "),
        (r"\leq", " 작거나 같다 "), ("≤", " 작거나 같다 "),
        (r"\geq", " 크거나 같다 "), ("≥", " 크거나 같다 "),
        (r"\neq", " 같지 않다 "), ("≠", " 같지 않다 "),
        (r"\times", " 곱하기 "), ("×", " 곱하기 "), (r"\cdot", " 곱하기 "), ("·", " 곱하기 "),
        (r"\div", " 나누기 "), ("÷", " 나누기 "), (r"\pm", " 플러스 마이너스 "), ("±", " 플러스 마이너스 "),
        ("+", " 더하기 "), ("-", " 마이너스 "), ("=", " 은 "),
    ] {
        out = out.replace(k, v);
    }

    out = match verbosity {
        MathVerbosity::Precision => out.replace('(', " 괄호 열고 ").replace(')', " 괄호 닫고 "),
        _ => out.replace(['(', ')'], ", "),
    };

    out = hangulize_math_tokens(&out);
    normalize_spaces(&out)
}

pub use number_ko::normalize_plain_numbers_ko;

pub fn normalize_math_for_verification(text: &str) -> String {
    let mut s = hangulize_math_tokens(&number_ko::normalize_plain_numbers_ko(text));
    for (from, to) in [
        ("플러스", "더하기"), ("마이너스", "빼기"), ("이퀄", "는"),
        ("곱셈", "곱하기"), ("나눗셈", "나누기"), ("제곱근", "루트"),
        ("+", "더하기"), ("-", "빼기"), ("=", "는"),
        ("×", "곱하기"), ("÷", "나누기"), ("π", "파이"),
    ] {
        s = s.replace(from, to);
    }
    normalize_spaces(&s)
}

fn hangulize_math_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for raw_tok in s.split_whitespace() {
        let expanded = number_ko::expand_math_compound_token(raw_tok);
        for sub in expanded.split_whitespace() {
            let mapped = match sub.to_ascii_lowercase().as_str() {
                "a" => "에이", "b" => "비", "c" => "씨", "d" => "디", "e" => "이",
                "f" => "에프", "g" => "지", "h" => "에이치", "i" => "아이", "j" => "제이",
                "k" => "케이", "l" => "엘", "m" => "엠", "n" => "엔", "o" => "오",
                "p" => "피", "q" => "큐", "r" => "알", "s" => "에스", "t" => "티",
                "u" => "유", "v" => "브이", "w" => "더블유", "x" => "엑스", "y" => "와이", "z" => "제트",
                _ => sub,
            };
            out.push_str(mapped);
            out.push(' ');
        }
    }
    out
}

fn replace_fractions_recursive(input: &str) -> String {
    let mut s = input.to_string();
    while let Some(pos) = s.find(r"\frac{") {
        let rest = &s[pos + 6..];
        if let Some((num, after_num)) = extract_braced(rest) {
            if let Some(after_open) = after_num.strip_prefix('{') {
                if let Some((den, tail)) = extract_braced(after_open) {
                    s = format!("{} {} 분의, {} {}", &s[..pos], den.trim(), num.trim(), tail);
                    continue;
                }
            }
        }
        break;
    }
    s
}

fn extract_braced(s: &str) -> Option<(&str, &str)> {
    let mut depth = 1usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 { return Some((&s[..i], &s[i + 1..])); }
            }
            _ => {}
        }
    }
    None
}

fn estimate_complexity(latex: &str) -> usize {
    latex.matches('\\').count() + latex.matches('{').count()
}

fn normalize_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::number_ko::*;
    use ab_core::models::MathVerbosity::*;

    // 후행 조사까지 포함한 인라인 수식 치환 (ab-parser 로직의 축소판)
    fn inline(latex: &str, trail: &str) -> String {
        let m = latex_to_korean(latex, Natural);
        format!("{}{}", m, fix_korean_postposition(&m, trail))
    }

    #[test]
    fn m2_acceptance_postposition() {
        assert_eq!(inline("x^2", "은"), "엑스 제곱은");
        assert_eq!(inline(r"\pi", "가"), "파이가");
    }

    #[test]
    fn m2_acceptance_fraction_reorder() {
        assert_eq!(latex_to_korean(r"\frac{2x+1}{3.14}", Natural), "삼 점 일 사 분의, 이 엑스 더하기 일");
    }

    #[test]
    fn postposition_does_not_mangle_non_particles() {
        assert_eq!(fix_korean_postposition("파이", "이다"), "이다"); // 원안: "가다"
        assert_eq!(fix_korean_postposition("엔", "은행"), "은행");
        assert_eq!(fix_korean_postposition("엑스 제곱", "으로"), "으로");
        assert_eq!(fix_korean_postposition("에이 제곱", "으로"), "으로");
        assert_eq!(fix_korean_postposition("파이", "으로"), "로");
        assert_eq!(fix_korean_postposition("알", "으로"), "로"); // ㄹ받침은 '로'
        assert_eq!(fix_korean_postposition("엑스", "과"), "와");
        assert_eq!(fix_korean_postposition("엠", "는도"), "은도");
    }

    #[test]
    fn numbers() {
        assert_eq!(korean_sino_number(0), "영");
        assert_eq!(korean_sino_number(1234), "천이백삼십사");
        assert_eq!(korean_sino_number(10), "십");
        assert_eq!(korean_sino_number(10_000), "만");
        assert_eq!(korean_sino_number(12_345), "만 이천삼백사십오");
        assert_eq!(korean_sino_number(100_000_000), "일억");
        assert!(korean_sino_number(u64::MAX).contains('경'));
        assert_eq!(expand_math_compound_token("3.14"), "삼 점 일 사");
        assert_eq!(expand_math_compound_token("2x"), "이 x");
    }

    #[test]
    fn verbosity_and_functions() {
        assert!(latex_to_korean("(a+b)", Precision).contains("괄호 열고"));
        assert!(!latex_to_korean("(a+b)", Natural).contains("괄호"));
        let long = r"\int_{0}^{1}\frac{\sqrt{x}}{\sqrt{y}}\alpha\beta\theta\Delta\pm\times\div";
        assert_eq!(latex_to_korean(long, Summary), "복잡한 수식이 이어집니다.");
        assert!(latex_to_korean(r"\sin x", Natural).contains("사인"));
    }

    #[test]
    fn verification_synonyms_are_stable() {
        assert_eq!(normalize_math_for_verification("a 플러스 b"), normalize_math_for_verification("a + b"));
        assert_eq!(normalize_math_for_verification("엑스 마이너스 와이"), normalize_math_for_verification("엑스 빼기 와이"));
    }
}
