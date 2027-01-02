//! 서비스의 panic은 띄운 일의 panic과 같은 글(`panicked: ..`)로 기록에 남는다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

struct Boom {
    name: &'static str,
    in_start: bool,
}

impl HostedService for Boom {
    fn name(&self) -> &str {
        self.name
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        assert!(!self.in_start, "start bug");
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { panic!("stop bug") })
    }
}

impl Drop for Boom {
    fn drop(&mut self) {
        panic!("drop bug");
    }
}

#[tokio::test]
async fn every_panic_is_logged_with_the_service_and_the_message() {
    let captured = Captured::default();
    let writer = captured.clone();
    let host = Host::builder("panic-logging")
        .content_root(empty_root("panic-logging"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer(move || writer.clone())
        .configure_services(|_, services| {
            services.add(Boom {
                name: "first",
                in_start: false,
            });
            services.add(Boom {
                name: "second",
                in_start: true,
            });
            Ok(())
        })
        .build()
        .expect("host builds");

    host.run_until(std::future::pending())
        .await
        .expect_err("the second did not start");

    let text = captured.text();
    for line in [
        "service failed to start service=second error=panicked: start bug",
        "service panicked while being dropped service=second error=panicked: drop bug",
        "service did not stop cleanly service=first error=panicked: stop bug",
        "service panicked while being dropped service=first error=panicked: drop bug",
        "application stopped",
    ] {
        assert!(text.contains(line), "missing {line:?} in: {text}");
    }
}
