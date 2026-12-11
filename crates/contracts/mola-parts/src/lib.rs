//! 파츠 계약.
//!
//! 코어(`crates/core`)와 파츠(`crates/parts`)는 이 크레이트와 `mola-types`에만 의존한다.
//! 코어가 파츠를 직접 부르거나 파츠가 다른 파츠를 직접 부르지 않는다(`cargo xtask deps`로 검사).
//! 계약을 바꾸면 버전을 올리고, 코어는 한 버전 전 계약까지 받는다.

/// 계약 버전.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractVersion {
    pub major: u16,
    pub minor: u16,
}

impl ContractVersion {
    /// `self`를 구현한 파츠를 `core`가 받을 수 있는지. 같은 major에서 한 minor 전까지 받는다.
    pub fn accepted_by(self, core: ContractVersion) -> bool {
        self.major == core.major && self.minor + 1 >= core.minor && self.minor <= core.minor
    }
}

/// 모든 파츠 구현이 시작할 때 코어에 알리는 것.
pub trait Part {
    /// 구현한 계약 이름. 예: `counter::CONTRACT`.
    fn contract(&self) -> &'static str;
    /// 구현한 계약 버전.
    fn contract_version(&self) -> ContractVersion;
    /// 지원하는 선택 기능. 없는 기능은 코어가 건너뛰거나 대신한다.
    fn capabilities(&self) -> &[&'static str];
}

// ---------- 저장 · 상태 ----------

/// ResourceStore 계약.
///
/// - 필수: 트랜잭션, revision, watch
/// - 선택 기능: —
pub mod resource_store {
    /// 계약 이름.
    pub const CONTRACT: &str = "resource_store";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Lease 계약.
///
/// - 필수: 획득 · 갱신, fencing 토큰
/// - 선택 기능: —
pub mod lease {
    /// 계약 이름.
    pub const CONTRACT: &str = "lease";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Counter 계약.
///
/// - 필수: 예약 · 보정 · TTL을 원자적으로
/// - 선택 기능: 차단 표시, 키-값 저장, 벡터 검색
pub mod counter {
    /// 계약 이름.
    pub const CONTRACT: &str = "counter";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Source 계약.
///
/// - 필수: 받기 · ack
/// - 선택 기능: 재전달
pub mod source {
    /// 계약 이름.
    pub const CONTRACT: &str = "source";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Trace 계약.
///
/// - 필수: 쓰기
/// - 선택 기능: 조회
pub mod trace {
    /// 계약 이름.
    pub const CONTRACT: &str = "trace";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Usage 계약.
///
/// - 필수: 쓰기 · 합치기 · 조회
/// - 선택 기능: —
pub mod usage {
    /// 계약 이름.
    pub const CONTRACT: &str = "usage";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// BlobStore 계약.
///
/// - 필수: 읽기 · 쓰기 · 범위 읽기
/// - 선택 기능: 미리 서명한 URL
pub mod blob_store {
    /// 계약 이름.
    pub const CONTRACT: &str = "blob_store";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Secrets 계약.
///
/// - 필수: 읽기
/// - 선택 기능: 바뀜 알림
pub mod secrets {
    /// 계약 이름.
    pub const CONTRACT: &str = "secrets";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Identity 계약.
///
/// - 필수: 로그인 확인
/// - 선택 기능: 그룹 조회
pub mod identity {
    /// 계약 이름.
    pub const CONTRACT: &str = "identity";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

// ---------- 노드 ----------

/// Node 계약.
///
/// - 필수: 등록 · 보고 · 실행 · 중지 · 상태 · 로그
/// - 선택 기능: 그룹 실행, 미리 받기, GPU 나누기
pub mod node {
    /// 계약 이름.
    pub const CONTRACT: &str = "node";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Cloud 계약.
///
/// - 필수: VM 만들기 · 지우기 · 목록
/// - 선택 기능: LB 등록, 디스크, 영역 목록
pub mod cloud {
    /// 계약 이름.
    pub const CONTRACT: &str = "cloud";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Runtime 계약.
///
/// - 필수: CRI 실행 · 중지 · 로그
/// - 선택 기능: 이미지 미리 받기
pub mod runtime {
    /// 계약 이름.
    pub const CONTRACT: &str = "runtime";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Network 계약.
///
/// - 필수: CNI 붙이기 · 떼기
/// - 선택 기능: 네트워크 정책, RDMA
pub mod network {
    /// 계약 이름.
    pub const CONTRACT: &str = "network";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Volume 계약.
///
/// - 필수: CSI 만들기 · 붙이기
/// - 선택 기능: 스냅샷, 공유 볼륨
pub mod volume {
    /// 계약 이름.
    pub const CONTRACT: &str = "volume";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Device 계약.
///
/// - 필수: 장치 목록 · 할당 · 헬스
/// - 선택 기능: MIG · 시분할 적용, 지표
pub mod device {
    /// 계약 이름.
    pub const CONTRACT: &str = "device";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

// ---------- 실행 · 외부 ----------

/// Engine 계약.
///
/// - 필수: 생성 스트림 · 중단 · usage
/// - 선택 기능: LoRA 올리기, KV · 대기열 신호, 토크나이저, 모델 여러 개, 여러 노드
pub mod engine {
    /// 계약 이름.
    pub const CONTRACT: &str = "engine";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Trainer 계약.
///
/// - 필수: 실행 · 지표 보고
/// - 선택 기능: 체크포인트 · 재개
pub mod trainer {
    /// 계약 이름.
    pub const CONTRACT: &str = "trainer";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Provider 계약.
///
/// - 필수: 요청 · 응답 형식 변환
/// - 선택 기능: 스트림, 임베딩, usage, 프롬프트 캐시, Batch, Realtime
pub mod provider {
    /// 계약 이름.
    pub const CONTRACT: &str = "provider";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

// ---------- 컴포넌트 안 · 빌드로만 교체 ----------

/// 스케줄러 파츠 계약.
///
/// - 필수: 거르기 · 점수 · 예약
/// - 선택 기능: —
pub mod sched {
    /// 계약 이름.
    pub const CONTRACT: &str = "sched";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// 컨트롤러 파츠 계약.
///
/// - 필수: 맞추기(reconcile)
/// - 선택 기능: —
pub mod controller {
    /// 계약 이름.
    pub const CONTRACT: &str = "controller";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// 승인 파츠 계약.
///
/// - 필수: 검사 · 기본값
/// - 선택 기능: —
pub mod admission {
    /// 계약 이름.
    pub const CONTRACT: &str = "admission";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// 디스패처 파츠 계약.
///
/// - 필수: 단계 하나(토크나이저 · 라우팅 · 가드레일 · 캐시)
/// - 선택 기능: —
pub mod dispatch {
    /// 계약 이름.
    pub const CONTRACT: &str = "dispatch";
    /// 현재 계약 버전.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

#[cfg(test)]
mod tests {
    use super::ContractVersion as V;

    #[test]
    fn accepts_one_minor_behind() {
        let core = V { major: 1, minor: 4 };
        assert!(V { major: 1, minor: 4 }.accepted_by(core));
        assert!(V { major: 1, minor: 3 }.accepted_by(core));
        assert!(!V { major: 1, minor: 2 }.accepted_by(core));
        assert!(!V { major: 1, minor: 5 }.accepted_by(core));
        assert!(!V { major: 2, minor: 4 }.accepted_by(core));
    }
}
