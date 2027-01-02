//! 기록이 일어난 일과 맞는다: 서비스가 `start`에서 멈추기로 하면 "application started"도, 시작하지 않은
//! 뒤 서비스의 "starting"도 남기지 않는다. 멈춘 까닭은 종료 코드를 정한 쪽을 남긴다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

/// 시작하면서 앱을 멈추기로 한다(예: 마이그레이션만 하고 끝내는 실행).
struct MigrateOnly(&'static str);

impl HostedService for MigrateOnly {
    fn name(&self) -> &str {
        self.0
    }

    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        cx.lifetime().stop_with("migrate only", 64);
        Box::pin(async { Ok(()) })
    }

    fn stop<'a>(&'a mut self, _cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

/// 서비스들을 등록해 돌린다. 모두 `MigrateOnly`라 첫 서비스가 시작하며 멈춘다.
async fn run(names: &'static [&'static str], captured: &Captured) {
    let host = Host::builder("start-logging")
        .content_root(empty_root("start-logging"))
        .env_vars(Vec::<(String, String)>::new())
        .args(["--logging.level=debug"])
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(move |_, services| {
            for name in names {
                services.add(MigrateOnly(name));
            }
            Ok(())
        })
        .build()
        .expect("host builds");
    let lifetime = host.lifetime();

    let result = host.run_until(std::future::pending()).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(lifetime.exit_code(), 64);
}

#[tokio::test]
async fn a_stop_asked_by_a_start_does_not_claim_later_steps_happened() {
    // 구독자는 첫 호스트가 한 번 켜고, 두 번째도 거기에 기록한다.
    let captured = Captured::default();

    run(&["last"], &captured).await;
    run(&["first", "never-started"], &captured).await;

    let text = captured.text();
    assert_eq!(text.matches("stop requested").count(), 2, "got: {text}");
    assert!(!text.contains("application started"), "got: {text}");
    assert!(text.contains("starting service=first"), "got: {text}");
    assert!(
        !text.contains("starting service=never-started"),
        "got: {text}"
    );
}

#[tokio::test]
async fn the_logged_reason_is_the_one_that_chose_the_exit_code() {
    // 신호와 멈춤 요청이 함께 오면 어느 쪽을 먼저 볼지 정해져 있지 않으므로 여러 번 본다.
    for _ in 0..32 {
        let host = Host::builder("both")
            .content_root(empty_root("both"))
            .env_vars(Vec::<(String, String)>::new())
            .logging(false)
            .build()
            .expect("host builds");
        let lifetime = host.lifetime();
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer({
                let captured = captured.clone();
                move || captured.clone()
            })
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let asked = lifetime.clone();
        host.run_until(async move {
            tokio::task::yield_now().await;
            asked.stop_with("new version", 76);
        })
        .await
        .expect("a clean stop");

        assert_eq!(lifetime.exit_code(), 76);
        let text = captured.text();
        assert!(text.contains("new version"), "got: {text}");
        assert!(!text.contains("shutdown signal received"), "got: {text}");
    }
}
