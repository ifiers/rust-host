//! 끝난 워커를 못 멈춘 것으로 기록하지 않는다. 앞선 서비스가 유예를 다 써서 마감이 이미 지났어도, 먼저
//! 끝났거나 멈추라는 말을 듣고 곧 끝나면 끝난 것이다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext, background};

/// 마감이 될 때까지 멈추지 않는다.
struct UsesTheWholeGrace;

impl HostedService for UsesTheWholeGrace {
    fn name(&self) -> &str {
        "slow"
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        let deadline = cx.deadline();
        Box::pin(async move {
            deadline.cancelled().await;
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn finished_workers_are_not_reported_as_still_running() {
    let captured = Captured::default();
    let host = Host::builder("finished-worker")
        .content_root(empty_root("finished-worker"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(|_, services| {
            // 여럿이라, 끝난 일과 지난 마감 가운데 무작위로 고르면 거의 반드시 드러난다.
            for _ in 0..32 {
                services.add(background("done", |_| async { Ok(()) }));
                services.add(background("quick", |stopping| async move {
                    stopping.cancelled().await;
                    Ok(())
                }));
            }
            services.add(UsesTheWholeGrace);
            Ok(())
        })
        .build()
        .expect("host builds");

    host.run_until(async {}).await.expect("runs");

    let text = captured.text();
    assert!(text.contains("shutdown grace elapsed"), "got: {text}");
    assert!(!text.contains("did not stop cleanly"), "got: {text}");
    assert!(!text.contains("still"), "got: {text}");
}
