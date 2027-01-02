//! 실패의 기록: 시작 실패와 멈춤 실패도 원인 사슬까지 남긴다(stderr를 버리는 곳에서는 기록뿐이다).
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use std::fmt;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

/// 원인이 있는 오류.
#[derive(Debug)]
struct Outer(&'static str, std::io::Error);

impl fmt::Display for Outer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Outer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.1)
    }
}

fn outer(what: &'static str, cause: &'static str) -> BoxError {
    Box::new(Outer(what, std::io::Error::other(cause)))
}

/// 시작은 되고 멈추다 실패한다.
struct BadStop;

impl HostedService for BadStop {
    fn name(&self) -> &str {
        "bad-stop"
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Err(outer("cannot close store", "disk full")) })
    }
}

/// 시작하지 못한다.
struct BadStart;

impl HostedService for BadStart {
    fn name(&self) -> &str {
        "bad-start"
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Err(outer("cannot open store", "access denied")) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn failed_starts_and_stops_are_logged_with_their_causes() {
    let captured = Captured::default();
    let host = Host::builder("failure-logging")
        .content_root(empty_root("failure-logging"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(|_, services| {
            services.add(BadStop).add(BadStart);
            Ok(())
        })
        .build()
        .expect("host builds");

    let result = host.run_until(std::future::pending()).await;

    assert!(result.is_err(), "{result:?}");
    let text = captured.text();
    for line in [
        "cannot open store: access denied",
        "cannot close store: disk full",
        // 시작하지 못해도 멈춤의 처음과 끝을 남긴다.
        "application stopping",
        "application stopped",
    ] {
        assert!(text.contains(line), "missing {line:?} in: {text}");
    }
}
