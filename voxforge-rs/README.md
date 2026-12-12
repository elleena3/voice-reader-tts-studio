# VoxForge-RS

CPU 전용·RAM 24GB 이하 환경에서 한국어 도서를 다화자 오디오북(M4B + SRT/LRC)으로 변환하는 순수 Rust 워크스페이스.
설계 명세: [`docs/SPEC_v1.1.md`](docs/SPEC_v1.1.md) (원본 [`v1.0`](docs/SPEC_v1.0_original.md) 보존) · 구현 중 발견한 결함과 수정은 [`docs/SPEC_v1.1_CHANGES.md`](docs/SPEC_v1.1_CHANGES.md) (**마일스톤별 실제 검증 범위 표 포함**).

## 현재 상태 (초기 완성본 v0.1)
`.txt` → 청크화 → (LLM/외부 대본) 화자·감정 → 보이스 배정·앵커 → **실제 TTS 합성 + 실제 ASR/화자 임베딩 역검증 + 재시도** → M4B/SRT/LRC 까지
실제 모델로 끝까지 동작합니다(한국어, CPU). 실제로 확인된 범위와 한계는 [`SPEC_v1.1_CHANGES.md`](docs/SPEC_v1.1_CHANGES.md)의 표를 따르세요.

| 단계 | 백엔드 | 비고 |
|---|---|---|
| Phase 1 대본 분석 | llama.cpp `llama-server` + Qwen3.5-4B | **4B는 화자 분석 품질 부족** → 원문 충실도 검증 실패 시 나레이터 폴백. 더 큰 모델/외부 JSON은 `import-script` |
| TTS | Supertonic-3 ONNX (프리셋 보이스 F1–F5/M1–M5, 클로닝 없음) | RTF≈0.16~0.25 |
| 역검증 ASR | Cohere Transcribe 2 Nano (transcribe.cpp) | 호출당 ≈0.3s |
| 음색 검증 | WeSpeaker ResNet34 ONNX | 보이스가 고유한 화자에만 앵커 |
| 미구현 | Qwen3-TTS(클로닝/보이스 디자인), `.epub`, Tauri UI, 2B 심판 | |

## 준비물 (저장소에 포함되지 않음)
`models/`(gitignore): `wespeaker.onnx`, `cohere-nano-q4.gguf`, `qwen35-4b-q4.gguf`(선택), `st3/`(Supertone/supertonic-3의 `onnx/*`, `voice_styles/*`).
외부 바이너리: `libonnxruntime.so`(PyPI `onnxruntime` 휠 안), `transcribe-cli`([transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) 소스 빌드), `llama-server`(llama.cpp, 선택).

## 설치 (Windows) — 그래픽 화면(UI)
`voxforge-setup-<버전>.exe`를 실행하면 **바탕화면과 시작 메뉴에 "VoxForge" 바로가기**가 생깁니다(사용자 단위 설치, 관리자 권한 불필요).
바로가기를 열면 앱 창(Edge)이 뜨고 5단계로 진행합니다.
1. **책 넣기** — .txt/.epub (처음 한 번 음성 모델·ffmpeg 내려받기)
2. **목소리 정하기** — 해설 목소리, 대사/해설 나누기, 등장인물과 목소리 배정(수동 또는 🤖 AI 자동 분석)
3. **소리 만들기** — 만들고 → 받아쓰기로 책과 비교(통과/경고/실패), 실패 문장 다시 만들기
4. **듣고 고치기** — 파형과 문장 목록 연동, 문장별 글·목소리·씨앗·볼륨·속도·쉼·앞뒤 무음 수정 후 그 문장만 재합성, AI 재청취(글자 차이 표시)
5. **완성하기** — MP3(비트레이트·음량 맞춤·장별 분리) / M4B

🧩 **모델 관리자**: 모델별 설명·내 PC 적합도·측정값·크기를 보고 받기/삭제/🧪테스트(Supertonic-3, WeSpeaker), 추천 일괄 받기·전부 받기(이어받기·sha256 검증).
🎧 **목소리 비교**: 같은 문장을 여러 목소리·품질로 만들어 시간(RTF)과 소리를 비교, 블라인드 모드 지원.
카탈로그는 `catalog.json`(내장, 갱신 가능)에서 읽습니다.

**알려진 한계:** 이 프로그램은 리눅스에서 교차 컴파일했고 **Windows에서 직접 실행해 보지 못했습니다.** `transcribe-cli`·`qwen-tts`의 Windows 빌드가 없어 받아쓰기 검증 모델과 Qwen3-TTS는 "Windows 실행 엔진 준비 중"으로 표시되며 받기가 막혀 있습니다. llama.cpp(AI 분석 엔진)는 내려받을 때 릴리스에서 Windows용 CPU 파일을 찾는데, 파일 이름 규칙은 실제로 확인하지 못했습니다. 4단계는 문장 단위 편집기이며 파형을 직접 자르는 편집기는 아닙니다.
받아쓰기 검증기(`transcribe-cli`)가 없으면 문장이 정확히 읽혔는지는 검증하지 않고 소리 신호 검사만 합니다(화면에 안내가 표시됨).
설치 파일은 코드 서명이 없어 SmartScreen 경고가 뜰 수 있습니다.

**자동 업데이트:** 앱 화면에 새 버전 알림이 뜨고 [지금 업데이트]로 내려받아 설치합니다(CLI: `voxforge update [--check] [-y]`).
내려받은 설치 파일은 릴리스의 `.sha256`과 대조해 불일치하면 삭제·중단합니다. 알림 끄기(CLI): `VOXFORGE_NO_UPDATE_CHECK=1`.
릴리스 발행: `voxforge-vX.Y.Z` 태그 푸시 → `.github/workflows/voxforge-release.yml`. 로컬 빌드: `scripts/build_windows_installer.sh`.

## 사용
```bash
cargo test --workspace            # ffmpeg/ffprobe 필요. 모델 불필요(MOCK 포함)
cargo build --release -p ab-app --features onnx
V=target/release/voxforge
L="--ort-lib /path/libonnxruntime.so --models-dir models"
$V init book.txt ./proj                          # 인코딩 복구·Reflow·청크화
$V import-script ./proj script.json              # (또는 analyze --server-bin … 로 로컬 LLM 사용)
$V anchors ./proj $L                             # 보이스 배정 + 앵커 임베딩
$V build ./proj --real $L --asr-bin /path/transcribe-cli
$V review ./proj && $V export ./proj             # book.m4b / .srt / .lrc
# 하이브리드: 주요 인물만 Qwen3-TTS 클로닝(느림, RTF≈4–7). 참조 wav ≥3초 + 전사 필요
$V set-voice-ref ./proj char_chulsoo ref.wav "참조 문장 전사" $L
$V build ./proj --real $L --asr-bin /path/transcribe-cli --qwen-bin /path/qwen-tts --qwen-libs /path/libdir
# 화자 분석은 9B 이상 LLM 권장(4B는 대사 화자 분리 실패, docs/SPEC_v1.1_CHANGES.md §D)
$V build ./proj --mock                           # 모델 없이 배선만 확인(사인파, 음성 아님)
```
실제 모델 라이브 테스트(수동): `VOXFORGE_ORT_LIB=… VOXFORGE_MODELS=… VOXFORGE_ASR_BIN=… cargo test --features onnx -- --ignored`
