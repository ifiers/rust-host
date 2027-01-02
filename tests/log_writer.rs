//! 로그 출력 자리: 앱이 준 writer로 호스트의 기록이 간다(파일·돌려 쓰기는 앱이 고른 라이브러리 몫).
//!
//! 전역 구독자는 프로세스에 한 번만 켜지므로 이 시험은 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::Host;

#[test]
fn host_logs_go_to_the_writer_the_app_gives() {
    let captured = Captured::default();
    let writer = captured.clone();

    Host::builder("log-writer")
        .content_root(empty_root("log-writer"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer(move || writer.clone())
        .build()
        .expect("host builds");

    let text = captured.text();
    assert!(text.contains("host built"), "got: {text:?}");
    assert!(
        !text.contains('\u{1b}'),
        "no colour codes in a writer: {text:?}"
    );
}
