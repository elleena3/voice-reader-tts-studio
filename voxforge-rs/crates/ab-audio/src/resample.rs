use anyhow::Result;
use rubato::{FftFixedIn, Resampler};

/// 모노 리샘플. v1.1: 원안은 마지막 청크를 0으로 채워 `process`하고 필터 지연/꼬리를 flush하지 않아
/// 출력이 지연·절단됐다. 이제 `process_partial`로 마지막 조각과 flush를 처리하고 시작 지연을 보상한다.
pub fn resample_mono(input: &[f32], src_sr: u32, dst_sr: u32) -> Result<Vec<f32>> {
    if src_sr == dst_sr || input.is_empty() {
        return Ok(input.to_vec());
    }
    let expected = ((input.len() as u64 * dst_sr as u64) / src_sr as u64) as usize;
    let mut rs = FftFixedIn::<f32>::new(src_sr as usize, dst_sr as usize, 1024, 2, 1)?;
    let delay = rs.output_delay();
    let mut out: Vec<f32> = Vec::with_capacity(expected + delay + 4096);

    let mut pos = 0usize;
    loop {
        let need = rs.input_frames_next();
        if pos + need > input.len() {
            break;
        }
        let w = rs.process(&[&input[pos..pos + need]], None)?;
        out.extend_from_slice(&w[0]);
        pos += need;
    }
    let rest = &input[pos..];
    let rest_wave = [rest];
    let w = rs.process_partial(if rest.is_empty() { None } else { Some(&rest_wave[..]) }, None)?;
    out.extend_from_slice(&w[0]);
    // 필터 꼬리를 밀어내기 위해 무입력 flush를 반복(지연분만큼 확보될 때까지)
    let mut guard = 0;
    while out.len() < expected + delay && guard < 8 {
        let w = rs.process_partial::<&[f32]>(None, None)?;
        if w[0].is_empty() {
            break;
        }
        out.extend_from_slice(&w[0]);
        guard += 1;
    }
    let start = delay.min(out.len());
    let mut res: Vec<f32> = out[start..].to_vec();
    res.truncate(expected);
    res.resize(expected, 0.0);
    Ok(res)
}
