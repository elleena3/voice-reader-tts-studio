//! Kaldi 호환 80-bin 로그 멜 Fbank(WeSpeaker 입력). 16kHz, 25ms 창/10ms 시프트, 프리엠퍼시스 0.97,
//! 해밍 창, 512-pt FFT, 20–8000Hz 멜 필터, 정수 PCM 스케일(×32768), 발화 단위 평균 정규화(CMN).

use std::f32::consts::PI;

pub const N_MELS: usize = 80;
const FRAME: usize = 400;
const SHIFT: usize = 160;
const NFFT: usize = 512;

fn hz_to_mel(f: f32) -> f32 {
    1127.0 * (1.0 + f / 700.0).ln()
}

fn mel_bank() -> Vec<Vec<f32>> {
    let (lo, hi) = (hz_to_mel(20.0), hz_to_mel(8000.0));
    let delta = (hi - lo) / (N_MELS as f32 + 1.0);
    let bin_hz = 16000.0 / NFFT as f32;
    (0..N_MELS)
        .map(|m| {
            let (l, c, r) = (lo + m as f32 * delta, lo + (m as f32 + 1.0) * delta, lo + (m as f32 + 2.0) * delta);
            (0..NFFT / 2)
                .map(|k| {
                    let mel = hz_to_mel(k as f32 * bin_hz);
                    if mel > l && mel < r {
                        if mel <= c { (mel - l) / (c - l) } else { (r - mel) / (r - c) }
                    } else {
                        0.0
                    }
                })
                .collect()
        })
        .collect()
}

/// 반복형 radix-2 FFT(제자리). re/im 길이는 2의 거듭제곱.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * PI / len as f32;
        for i in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = ((ang * k as f32).cos(), (ang * k as f32).sin());
                let (a, b) = (i + k, i + k + len / 2);
                let (tr, ti) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

/// 반환: (프레임 수, 프레임×80 평탄화). 입력이 한 프레임보다 짧으면 `None`.
pub fn fbank_cmn(pcm_16k: &[f32]) -> Option<(usize, Vec<f32>)> {
    if pcm_16k.len() < FRAME {
        return None;
    }
    let n = 1 + (pcm_16k.len() - FRAME) / SHIFT;
    let bank = mel_bank();
    let win: Vec<f32> = (0..FRAME).map(|i| 0.54 - 0.46 * (2.0 * PI * i as f32 / (FRAME as f32 - 1.0)).cos()).collect();
    let mut out = vec![0f32; n * N_MELS];
    for t in 0..n {
        let s = &pcm_16k[t * SHIFT..t * SHIFT + FRAME];
        let mean = s.iter().map(|x| x * 32768.0).sum::<f32>() / FRAME as f32;
        let mut buf: Vec<f32> = s.iter().map(|x| x * 32768.0 - mean).collect();
        for i in (1..FRAME).rev() {
            buf[i] -= 0.97 * buf[i - 1];
        }
        buf[0] -= 0.97 * buf[0];
        let mut re = vec![0f32; NFFT];
        let mut im = vec![0f32; NFFT];
        for i in 0..FRAME {
            re[i] = buf[i] * win[i];
        }
        fft(&mut re, &mut im);
        let power: Vec<f32> = (0..NFFT / 2).map(|k| re[k] * re[k] + im[k] * im[k]).collect();
        for m in 0..N_MELS {
            let e: f32 = bank[m].iter().zip(&power).map(|(w, p)| w * p).sum();
            out[t * N_MELS + m] = e.max(f32::EPSILON).ln();
        }
    }
    for m in 0..N_MELS {
        let mean = (0..n).map(|t| out[t * N_MELS + m]).sum::<f32>() / n as f32;
        for t in 0..n {
            out[t * N_MELS + m] -= mean;
        }
    }
    Some((n, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_count_and_cmn_zero_mean() {
        let pcm: Vec<f32> = (0..16000).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let (n, f) = fbank_cmn(&pcm).unwrap();
        assert_eq!(n, 1 + (16000 - 400) / 160);
        assert_eq!(f.len(), n * N_MELS);
        for m in 0..N_MELS {
            let mean = (0..n).map(|t| f[t * N_MELS + m]).sum::<f32>() / n as f32;
            assert!(mean.abs() < 1e-3, "{m}: {mean}");
        }
        assert!(fbank_cmn(&pcm[..100]).is_none());
    }

    #[test]
    fn fft_matches_a_pure_tone_peak() {
        let mut re: Vec<f32> = (0..512).map(|i| (2.0 * PI * 32.0 * i as f32 / 512.0).cos()).collect();
        let mut im = vec![0.0; 512];
        fft(&mut re, &mut im);
        let mag: Vec<f32> = (0..256).map(|k| re[k] * re[k] + im[k] * im[k]).collect();
        let peak = mag.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap()).unwrap().0;
        assert_eq!(peak, 32);
    }
}
