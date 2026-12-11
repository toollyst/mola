# aip

온프렘에 설치하는 AI 플랫폼. 서버와 서버 사이 네트워크만 있으면 나머지(배치 · 실행 · 재기동 · 요청 경로)를 맡는다.
k8s처럼 노드를 붙이면 모델 서빙 · 학습을 띄우고, k8s에 없는 요청 경로(API 키 · RPM/TPM 한도 · 토큰 세기 · 추적 · 사용량)는 여러 개 뜨는 디스패처가 맡는다.

> 이름(`aip`)은 임시다.

## 저장소 구조

| 경로 | 내용 | 의존할 수 있는 것 |
|---|---|---|
| `api/` | 계약 원본. 리소스 스키마(`resources/`), 외부 파츠 gRPC(`proto/`) | — |
| `crates/contracts/` | 계약 크레이트. 리소스 타입, 파츠 trait, 적합성 테스트, 가짜 구현 | contracts |
| `crates/core/` | 코어. API 서버, 스케줄러, 컨트롤러, 디스패처, 노드 에이전트, 수집기, 서빙 | contracts, core |
| `crates/parts/` | 파츠 구현. 파츠마다 담당이 따로 있다 | contracts |
| `bins/` | 바이너리 7개. 코어와 기본 파츠를 조립만 한다 | 아무거나 |
| `plugins/` | 공식 외부 파츠(gRPC, 언어 무관) | `api/proto` |
| `sdk/` | `api/resources`에서 생성하는 SDK | — |
| `dev/` | 기여자용 로컬 실행 | — |
| `tests/e2e/` | 기본 파츠 조합으로 끝에서 끝 테스트 | — |
| `xtask/` | 저장소 작업(`cargo xtask deps` 등) | — |

설치(패키지, 폐쇄망 반입, 클라우드 설치)는 이 저장소에 두지 않고 별도 저장소에서 만든다.

## 개발

```sh
cargo build
cargo test
cargo xtask deps      # 의존 방향 검사
cargo deny check      # 라이선스 · 보안 권고
```

## 라이선스

Apache-2.0. 기여는 DCO(커밋에 `Signed-off-by`)로 받는다. [CONTRIBUTING.md](CONTRIBUTING.md) 참고.
