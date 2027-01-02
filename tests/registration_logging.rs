//! 등록 단계의 실패도 원인 사슬까지 기록한다(stderr를 버리는 곳에서는 기록뿐이다). 호스트가 쥔 guard는
//! `build`가 `Err`로 돌아올 때 버려지므로, 부른 쪽이 뒤늦게 남기는 기록은 그 writer에 닿지 않는다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::{Host, HostError};

#[test]
fn a_failed_registration_is_logged_with_its_cause() {
    let captured = Captured::default();
    let result = Host::builder("registration-logging")
        .content_root(empty_root("registration-logging"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(|_, _| Err(HostError::Services("queue is down".into())))
        .build();

    assert!(result.is_err());
    let text = captured.text();
    assert!(
        text.contains("cannot register services: queue is down"),
        "got: {text:?}"
    );
}
