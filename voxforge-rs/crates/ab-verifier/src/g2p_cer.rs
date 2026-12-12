//! 한국어 G2P 근사 발음열 및 자모 CER.
//!
//! v1.1: 원안은 `ㄱ+ㄹ → ㅇ+ㄴ`(독립→동닙) 같은 ㄹ 비음화가 없어서 M2 합격 테스트 ③이 통과할 수 없었고,
//! 겹받침 ㄽ/ㄾ/ㄿ/ㅀ/ㄲ/ㅋ 대표음, 겹받침 연음(읽어→일거), 격음화(ㅎ)도 누락돼 있었다.
//! 표기 입력(`독립과 학교`)과 발음 표기 입력(`동닙과 학꾜`)이 **같은 발음열**로 수렴하는 것을 목표로 한다.

#[derive(Debug, Clone, Copy)]
struct HangulParts {
    cho: usize,
    jung: usize,
    jong: usize,
}

// 초성 인덱스
const CHO_G: usize = 0;
const CHO_GG: usize = 1;
const CHO_N: usize = 2;
const CHO_D: usize = 3;
const CHO_DD: usize = 4;
const CHO_R: usize = 5;
const CHO_M: usize = 6;
const CHO_B: usize = 7;
const CHO_BB: usize = 8;
const CHO_S: usize = 9;
const CHO_SS: usize = 10;
const CHO_NG: usize = 11;
const CHO_J: usize = 12;
const CHO_JJ: usize = 13;
const CHO_CH: usize = 14;
const CHO_K: usize = 15;
const CHO_T: usize = 16;
const CHO_H: usize = 18;
const JUNG_I: usize = 20;

// 종성 인덱스
const J_G: usize = 1;
const J_N: usize = 4;
const J_D: usize = 7;
const J_L: usize = 8;
const J_M: usize = 16;
const J_B: usize = 17;
const J_NG: usize = 21;
const J_H: usize = 27;

fn decompose(c: char) -> Option<HangulParts> {
    let code = c as u32;
    if !(0xAC00..=0xD7A3).contains(&code) {
        return None;
    }
    let idx = (code - 0xAC00) as usize;
    Some(HangulParts { cho: idx / 588, jung: (idx % 588) / 28, jong: idx % 28 })
}

fn compose(p: HangulParts) -> char {
    char::from_u32(0xAC00 + (p.cho * 588 + p.jung * 28 + p.jong) as u32).unwrap_or(' ')
}

/// 홑받침 종성 → 같은 소리의 초성(연음용). ㅎ(27)은 소리가 없으므로 None.
fn jong_to_cho(j: usize) -> Option<usize> {
    Some(match j {
        1 => 0, 2 => 1, 4 => 2, 7 => 3, 8 => 5, 16 => 6, 17 => 7, 19 => 9, 20 => 10,
        22 => 12, 23 => 14, 24 => 15, 25 => 16, 26 => 17,
        _ => return None,
    })
}

/// 겹받침 → (남는 종성, 뒤로 넘어가는 초성). 모음 앞(연음) 용.
fn split_cluster(j: usize) -> Option<(usize, Option<usize>)> {
    Some(match j {
        3 => (J_G, Some(CHO_SS)),   // ㄳ (넋이→넉씨)
        5 => (J_N, Some(CHO_J)),    // ㄵ
        6 => (J_N, None),           // ㄶ (ㅎ 탈락)
        9 => (J_L, Some(CHO_G)),    // ㄺ
        10 => (J_L, Some(CHO_M)),   // ㄻ
        11 => (J_L, Some(CHO_B)),   // ㄼ
        12 => (J_L, Some(CHO_SS)),  // ㄽ (곬이→골씨)
        13 => (J_L, Some(CHO_T)),   // ㄾ
        14 => (J_L, Some(17)),      // ㄿ
        15 => (J_L, None),          // ㅀ
        18 => (J_B, Some(CHO_SS)),  // ㅄ (값이→갑씨)
        _ => return None,
    })
}

/// 자음 앞 대표음 (음절말 중화·겹받침 단순화).
fn representative(j: usize) -> usize {
    match j {
        2 | 3 | 9 | 24 => J_G,
        5 | 6 => J_N,
        11 | 12 | 13 | 15 => J_L,
        10 => J_M,
        14 | 18 | 26 => J_B,
        19 | 20 | 22 | 23 | 25 => J_D,
        other => other,
    }
}

fn apply_pair(a: &mut HangulParts, b: &mut HangulParts) {
    if a.jong == 0 {
        return;
    }
    // ---- 모음(ㅇ초성) 앞: 구개음화 / 연음 ----
    if b.cho == CHO_NG {
        if a.jong == J_NG {
            return;
        }
        if b.jung == JUNG_I && (a.jong == J_D || a.jong == 25) {
            b.cho = if a.jong == J_D { CHO_J } else { CHO_CH };
            a.jong = 0;
            return;
        }
        if let Some((keep, next)) = split_cluster(a.jong) {
            a.jong = keep;
            if let Some(c) = next {
                b.cho = c;
            }
            return;
        }
        if a.jong == J_H {
            a.jong = 0; // ㅎ 탈락
            return;
        }
        if let Some(c) = jong_to_cho(a.jong) {
            b.cho = c;
            a.jong = 0;
        }
        return;
    }

    // ---- 격음화: ㅎ받침 + ㄱ/ㄷ/ㅈ, 또는 평폐쇄음받침 + ㅎ초성 ----
    if a.jong == J_H || matches!(a.jong, 6 | 15) {
        let aspirated = match b.cho {
            CHO_G => Some(CHO_K),
            CHO_D => Some(CHO_T),
            CHO_J => Some(CHO_CH),
            CHO_S => Some(CHO_SS),
            _ => None,
        };
        if let Some(c) = aspirated {
            b.cho = c;
            a.jong = if matches!(a.jong, 6 | 15) { representative(a.jong) } else { 0 };
            return;
        }
    }
    if b.cho == CHO_H {
        let asp = match representative(a.jong) {
            J_G => Some((CHO_K, 0)),
            J_D => Some((CHO_T, 0)),
            J_B => Some((17, 0)),
            _ => None,
        };
        if let Some((c, j)) = asp {
            b.cho = c;
            a.jong = j;
            return;
        }
    }

    // ---- 대표음 ----
    a.jong = representative(a.jong);

    // ---- ㄹ 비음화: ㅁ,ㅇ + ㄹ → ㄴ / ㄱ,ㅂ + ㄹ → ㄴ (이후 비음화로 ㅇ,ㅁ) ----
    if b.cho == CHO_R && matches!(a.jong, J_M | J_NG | J_G | J_B) {
        b.cho = CHO_N;
    }
    // ---- 유음화 ----
    if a.jong == J_N && b.cho == CHO_R {
        a.jong = J_L;
    } else if a.jong == J_L && b.cho == CHO_N {
        b.cho = CHO_R;
    }
    // ---- 비음화: 장애음 + ㄴ/ㅁ ----
    if b.cho == CHO_N || b.cho == CHO_M {
        match a.jong {
            J_G => a.jong = J_NG,
            J_D => a.jong = J_N,
            J_B => a.jong = J_M,
            _ => {}
        }
    }
    // ---- 경음화: 장애음 받침 + 평음 초성 ----
    if matches!(a.jong, J_G | J_D | J_B) {
        b.cho = match b.cho {
            CHO_G => CHO_GG,
            CHO_D => CHO_DD,
            CHO_B => CHO_BB,
            CHO_S => CHO_SS,
            CHO_J => CHO_JJ,
            other => other,
        };
    }
}

pub fn korean_g2p_approx(text: &str) -> String {
    let mut chars: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).collect();
    for i in 0..chars.len().saturating_sub(1) {
        let (Some(mut a), Some(mut b)) = (decompose(chars[i]), decompose(chars[i + 1])) else {
            continue;
        };
        apply_pair(&mut a, &mut b);
        chars[i] = compose(a);
        chars[i + 1] = compose(b);
    }
    chars.into_iter().collect()
}

fn to_jamo_vec(s: &str) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len() * 3);
    for c in s.chars() {
        if let Some(p) = decompose(c) {
            out.push(0x1100 + p.cho as u32);
            out.push(0x1161 + p.jung as u32);
            if p.jong != 0 {
                out.push(0x11A7 + p.jong as u32);
            }
        } else {
            out.push(c.to_ascii_lowercase() as u32);
        }
    }
    out
}

fn levenshtein_u32(a: &[u32], b: &[u32]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + usize::from(ca != cb));
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[derive(Debug, Clone, Copy)]
pub struct CerMetrics {
    pub full_jamo_cer: f32,
    pub tail_jamo_cer: f32,
}

pub fn compute_g2p_jamo_cer(reference: &str, hypothesis: &str) -> CerMetrics {
    let ref_norm = korean_g2p_approx(&ab_math::normalize_math_for_verification(reference));
    let hyp_norm = korean_g2p_approx(&ab_math::normalize_math_for_verification(hypothesis));

    let rj = to_jamo_vec(&ref_norm);
    let hj = to_jamo_vec(&hyp_norm);
    let full_jamo_cer = levenshtein_u32(&rj, &hj) as f32 / rj.len().max(1) as f32;

    // 말꼬리: 참조의 마지막 4음절 vs 가설의 마지막 4음절. 가설이 짧아 잘렸다면 거리가 커진다.
    let tail = |s: &str| -> Vec<u32> {
        let t: Vec<char> = s.chars().collect();
        to_jamo_vec(&t[t.len().saturating_sub(4)..].iter().collect::<String>())
    };
    let (trj, thj) = (tail(&ref_norm), tail(&hyp_norm));
    let tail_jamo_cer = levenshtein_u32(&trj, &thj) as f32 / trj.len().max(1) as f32;

    CerMetrics { full_jamo_cer, tail_jamo_cer }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m2_acceptance_orthography_equals_pronunciation() {
        let m = compute_g2p_jamo_cer("독립과 학교", "동닙과 학꾜");
        assert_eq!(m.full_jamo_cer, 0.0);
        assert_eq!(m.tail_jamo_cer, 0.0);
    }

    #[test]
    fn classic_rules() {
        let g = korean_g2p_approx;
        assert_eq!(g("같이"), "가치");     // 구개음화
        assert_eq!(g("해돋이"), "해도지");
        assert_eq!(g("신라"), "실라");     // 유음화
        assert_eq!(g("칼날"), "칼랄");
        assert_eq!(g("국물"), "궁물");     // 비음화
        assert_eq!(g("밥먹다"), "밤먹다".replace("먹다", "먹따")); // 비음화 + 경음화
        assert_eq!(g("심리"), "심니");     // ㄹ 비음화
        assert_eq!(g("값이"), "갑씨");     // 겹받침 연음
        assert_eq!(g("읽어"), "일거");
        assert_eq!(g("앉아"), "안자");     // 겹받침 연음 (용언 어간 뒤 경음화 '앉다→안따'는 형태소 정보가 필요해 근사 제외)
        assert_eq!(g("좋다"), "조타");     // 격음화
        assert_eq!(g("입학"), "이팍");
        assert_eq!(g("넓은"), "널븐");
        assert_eq!(g("닭이"), "달기");
    }

    #[test]
    fn different_text_has_nonzero_cer() {
        assert!(compute_g2p_jamo_cer("안녕하세요", "안녕하십니까").full_jamo_cer > 0.2);
        assert_eq!(compute_g2p_jamo_cer("", "").full_jamo_cer, 0.0);
    }

    #[test]
    fn truncated_tail_is_caught_by_tail_metric() {
        let r = "그날 저녁 낡은 항구 위로 짙은 안개가 천천히 내려앉았다";
        let cut = "그날 저녁 낡은 항구 위로 짙은 안개가 천천히 내려";
        let m = compute_g2p_jamo_cer(r, cut);
        assert!(m.tail_jamo_cer > 0.25, "tail {}", m.tail_jamo_cer);
        assert!(m.full_jamo_cer < 0.15); // 전체 CER만 보면 놓칠 수 있다 → 말꼬리 가중이 필요한 이유
    }

    #[test]
    fn math_synonyms_collapse_before_cer() {
        let m = compute_g2p_jamo_cer("엑스 더하기 와이", "엑스 플러스 와이");
        assert_eq!(m.full_jamo_cer, 0.0);
    }
}
