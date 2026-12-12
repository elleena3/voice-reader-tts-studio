//! cargo run -p ab-tts --features onnx --example st3_demo -- <lib.so> <model_dir> <out.wav> "텍스트"
use ab_tts::{supertonic::*, SynthRequest, TtsEngine};
use ab_core::models::EmotionTag;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    init_runtime(Some(std::path::Path::new(&a[1])))?;
    let t0 = std::time::Instant::now();
    let eng = SupertonicEngine::load(std::path::Path::new(&a[2]), 4, 5)?;
    eprintln!("load {:?}, voices {:?}", t0.elapsed(), eng.voices());
    let t1 = std::time::Instant::now();
    let r = eng.synthesize(&SynthRequest { text: a[4].clone(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some(a.get(5).cloned().unwrap_or("F1".into())), emotion: EmotionTag::Neutral, seed: 7, temperature: 0.7 }).await?;
    let dur = r.samples.len() as f32 / r.sample_rate as f32;
    let rms = (r.samples.iter().map(|x| x * x).sum::<f32>() / r.samples.len() as f32).sqrt();
    eprintln!("sr={} dur={dur:.2}s rms={rms:.4} synth={:?} rtf={:.2}", r.sample_rate, t1.elapsed(), t1.elapsed().as_secs_f32() / dur);
    let mut w = Vec::new();
    let n = (r.samples.len() * 2) as u32;
    w.extend(b"RIFF"); w.extend((36 + n).to_le_bytes()); w.extend(b"WAVEfmt "); w.extend(16u32.to_le_bytes()); w.extend(1u16.to_le_bytes()); w.extend(1u16.to_le_bytes());
    w.extend(r.sample_rate.to_le_bytes()); w.extend((r.sample_rate * 2).to_le_bytes()); w.extend(2u16.to_le_bytes()); w.extend(16u16.to_le_bytes()); w.extend(b"data"); w.extend(n.to_le_bytes());
    for s in &r.samples { w.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()); }
    std::fs::write(&a[3], w)?;
    Ok(())
}
