//! 시작 단계의 기록: 마지막 서비스가 `start`에서 멈추기로 하면 "application started"를 남기지 않는다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

/// 시작하면서 앱을 멈추기로 한다(예: 마이그레이션만 하고 끝내는 실행).
struct MigrateOnly;

impl HostedService for MigrateOnly {
    fn name(&self) -> &str {
        "migrate"
    }

    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        cx.lifetime().stop_with("migrate only", 64);
        Box::pin(async { Ok(()) })
    }

    fn stop<'a>(&'a mut self, _cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_stop_asked_by_the_last_start_does_not_claim_the_application_started() {
    let captured = Captured::default();
    let host = Host::builder("start-logging")
        .content_root(empty_root("start-logging"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(|_, services| {
            services.add(MigrateOnly);
            Ok(())
        })
        .build()
        .expect("host builds");
    let lifetime = host.lifetime();

    let result = host.run_until(std::future::pending()).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(lifetime.exit_code(), 64);
    let text = captured.text();
    assert!(text.contains("stop requested"), "got: {text:?}");
    assert!(!text.contains("application started"), "got: {text:?}");
}
