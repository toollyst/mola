# 기여 안내

## DCO

모든 커밋에 [Developer Certificate of Origin](https://developercertificate.org/) 서명을 붙인다.

```sh
git commit -s
```

`Signed-off-by: 이름 <이메일>` 줄이 없으면 CI가 PR을 막는다.

## 코어와 파츠

- 코어(`crates/core`)와 파츠(`crates/parts`)는 계약(`crates/contracts`)에만 의존한다.
- 코어가 파츠를, 파츠가 다른 파츠를 직접 부르지 않는다. `cargo xtask deps`가 검사한다.
- 새 파츠 구현은 그 계약의 적합성 테스트(`mola-conformance`)를 통과해야 한다.
- 계약을 바꾸는 PR은 계약 버전을 올리고, 코어는 한 버전 전 계약까지 받게 둔다.

## PR 전에

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask deps
```
