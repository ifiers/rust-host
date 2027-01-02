//! 다른 시험이 글을 보지 않는 기록 줄. 기록 줄도 계약이다(README 「버전 규칙」).
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use std::future::pending;
use std::time::Duration;

use common::{Captured, empty_root};
use host::{
    BoxError, BoxFuture, Host, HostBuilder, HostError, HostedService, ServiceOptions, StartContext,
    StopContext, background,
};

/// 시작이나 멈춤이 끝나지 않는 서비스.
struct Stuck {
    name: &'static str,
    starts: bool,
}

impl HostedService for Stuck {
    fn name(&self) -> &str {
        self.name
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        let starts = self.starts;
        Box::pin(async move { if starts { Ok(()) } else { pending().await } })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        let starts = self.starts;
        Box::pin(async move { if starts { pending().await } else { Ok(()) } })
    }
}

fn builder() -> HostBuilder {
    Host::builder("log-lines")
        .content_root(empty_root("log-lines"))
        .env_vars(Vec::<(String, String)>::new())
}

#[tokio::test(start_paused = true)]
async fn the_log_lines_keep_their_words() {
    let captured = Captured::default();
    let writer = captured.clone();
    let host = builder()
        .log_writer(move || writer.clone())
        .configure_services(|_, services| {
            services.add(background("leftover", |_| pending()));
            services.add(background("late", |stopping| async move {
                stopping.cancelled().await;
                Err("db gone".into())
            }));
            let limit = ServiceOptions::default().stop_timeout(Duration::from_secs(1));
            services.add_with(
                Stuck {
                    name: "stuck",
                    starts: true,
                },
                limit,
            );
            services.add(Stuck {
                name: "slow",
                starts: false,
            });
            Ok(())
        })
        .build()
        .expect("host builds");
    host.run_until(tokio::time::sleep(Duration::from_secs(1)))
        .await
        .expect_err("`late` failed");
    // 구독자는 이미 켜져 있다.
    let refused = builder()
        .log_writer(std::io::sink)
        .configure_services(|_, _| Err(HostError::Services("no queue".into())))
        .build();
    assert!(refused.is_err());

    let text = captured.text();
    for line in [
        " WARN stopping before this service finished starting service=slow",
        " WARN service stop deadline elapsed; asking it to hurry service=stuck stop_timeout_ms=1000",
        " WARN service still stopping; moving on service=stuck",
        "ERROR service failed while the host was stopping service=late task=late error=db gone",
        " WARN services still running; stopping anyway",
        " WARN a tracing subscriber was already set; log_writer is not used",
        "ERROR service registration failed error=",
    ] {
        assert!(text.contains(line), "no {line:?} in:\n{text}");
    }
}
