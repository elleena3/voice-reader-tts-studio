# VoxForge-RS

CPU 전용·RAM 24GB 이하 환경에서 한국어 도서를 다화자 오디오북(M4B + SRT/LRC)으로 변환하는 순수 Rust 워크스페이스.
설계 명세: [`docs/SPEC_v1.1.md`](docs/SPEC_v1.1.md) (원본 [`v1.0`](docs/SPEC_v1.0_original.md) 보존) · 구현 중 발견한 결함과 수정은 [`docs/SPEC_v1.1_CHANGES.md`](docs/SPEC_v1.1_CHANGES.md) (**마일스톤별 실제 검증 범위 표 포함**).

## 현재 상태
실제 TTS/ASR/LLM 모델·사이드카 없이 검증 가능한 부분(코어, 프로파일러, 수식·G2P, 오디오 마스터링, 파이프라인 배선)이 구현·테스트되어 있고,
모델이 필요한 단계(`analyze`, `anchors`, `bench`, 실제 `build`)는 어댑터 미연결 상태입니다. `build --mock`은 사인파로 배선만 확인합니다(음성이 아님).

## 사용
```bash
cargo test --workspace            # ffmpeg/ffprobe 필요(오디오 테스트)
cargo run -p ab-app -- profile --work-dir .
cargo run -p ab-app -- init book.txt ./proj
cargo run -p ab-app -- build ./proj --mock
cargo run -p ab-app -- export ./proj
```
