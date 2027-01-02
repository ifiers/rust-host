//! 멈추는 동안 난 실패는 난 때에 기록한다. 멈춤이 다 끝나기를 기다리면, 그 전에 프로세스가 끝났을 때
//! (Windows 콘솔 닫기, 두 번째 Ctrl+C) 기록이 남지 않는다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext, background};

/// 멈추는 데 3초 걸리고, 다 멈춘 때까지의 기록을 적어 둔다.
struct SlowStop {
    captured: Captured,
    seen: Arc<Mutex<String>>,
}

impl HostedService for SlowStop {
    fn name(&self) -> &str {
        "slow"
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            *self.seen.lock().expect("lock") = self.captured.text();
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_while_stopping_is_logged_when_it_happens() {
    let captured = Captured::default();
    let seen = Arc::new(Mutex::new(String::new()));
    let slow = SlowStop {
        captured: captured.clone(),
        seen: Arc::clone(&seen),
    };
    let host = Host::builder("late-failure")
        .content_root(empty_root("late-failure"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer(move || captured.clone())
        .configure_services(|_, services| {
            services.add(background("pump", |_| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Err("db gone".into())
            }));
            services.add(slow);
            Ok(())
        })
        .build()
        .expect("host builds");

    host.run_until(async {}).await.expect_err("the pump failed");

    let seen = seen.lock().expect("lock").clone();
    assert!(seen.contains("db gone"), "logged too late: {seen}");
}
