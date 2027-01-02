//! 서비스 하나가 panic해도 나머지 서비스는 정해진 순서로 멈춘다.
//!
//! `start`의 panic은 `start`가 돌려준 `Err`와, `stop`의 panic은 `stop`이 돌려준 `Err`와 같다.

mod common;

use std::error::Error as _;
use std::time::Duration;

use common::{Log, empty_root};
use host::{
    BoxError, BoxFuture, Host, HostError, HostedService, ServiceOptions, StartContext, StopContext,
};
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq)]
enum Bug {
    None,
    /// `start`가 미래값을 만들기 전에.
    StartCall,
    /// `start`가 기다리다가.
    StartAwait,
    /// 끝나지 않는 `start`가 버려질 때.
    StartDropped,
    StopCall,
    StopAwait,
    /// 끝나지 않는 `stop`이 버려질 때.
    StopDropped,
    /// 마감이 취소된 것을 보고.
    StopDeadline,
    /// 서비스가 버려질 때.
    ServiceDropped,
    /// `start`가 `Err`를 돌려준 뒤 서비스가 버려질 때.
    StartErrThenDropped,
    /// `start`가 글로 바꿀 수 없는 오류를 돌려준다.
    StartBadError,
    /// `stop`이 글로 바꿀 수 없는 오류를 돌려준다.
    StopBadError,
    /// `start`가 버려질 때 또 panic하는 값으로 panic한다.
    StartBadPayload,
    StopBadPayload,
    /// 띄운 일이 글로 바꿀 수 없는 오류로 끝난다.
    TaskBadError,
}

/// 글로 바꿀 때도, 버려질 때도 panic한다.
#[derive(Debug)]
struct BadError;

impl std::fmt::Display for BadError {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("display bug");
    }
}

impl std::error::Error for BadError {}

impl Drop for BadError {
    fn drop(&mut self) {
        panic!("error drop bug");
    }
}

/// 버려질 때 panic한다.
struct PanicOnDrop(&'static str);

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("{} bug", self.0);
    }
}

struct Service {
    name: &'static str,
    bug: Bug,
    /// `start`에서 먼저 정하는 종료 코드.
    code: Option<u8>,
    log: Log,
}

impl HostedService for Service {
    fn name(&self) -> &str {
        self.name
    }

    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        self.log.push(format!("start {}", self.name));
        if let Some(code) = self.code {
            cx.lifetime().stop_with("asked", code);
        }
        let (stopping, log, name) = (cx.stopping(), self.log.clone(), self.name);
        if self.bug == Bug::StartCall || self.bug == Bug::StartAwait {
            cx.spawn("task", async move {
                stopping.cancelled().await;
                log.push(format!("{name}'s task told to stop"));
                Ok(())
            });
        }
        if self.bug == Bug::TaskBadError {
            cx.spawn("task", async { Err(BadError.into()) });
        }
        assert!(self.bug != Bug::StartCall, "{} bug", self.name);
        Box::pin(async {
            match self.bug {
                Bug::StartAwait => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    panic!("{} bug", self.name);
                }
                Bug::StartDropped => {
                    let _bug = PanicOnDrop(self.name);
                    std::future::pending().await
                }
                Bug::StartErrThenDropped => Err("cannot start".into()),
                Bug::StartBadError => Err(BadError.into()),
                Bug::StartBadPayload => std::panic::panic_any(PanicOnDrop(self.name)),
                _ => Ok(()),
            }
        })
    }

    fn stop<'a>(&'a mut self, cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        self.log.push(format!("stop {}", self.name));
        assert!(self.bug != Bug::StopCall, "{} bug", self.name);
        Box::pin(async {
            match self.bug {
                Bug::StopAwait => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    panic!("{} bug", self.name);
                }
                Bug::StopDropped => {
                    let _bug = PanicOnDrop(self.name);
                    std::future::pending().await
                }
                Bug::StopBadError => Err(BadError.into()),
                Bug::StopBadPayload => std::panic::panic_any(PanicOnDrop(self.name)),
                Bug::StopDeadline => {
                    cx.deadline().cancelled().await;
                    panic!("{} bug", self.name);
                }
                _ => Ok(()),
            }
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if matches!(self.bug, Bug::ServiceDropped | Bug::StartErrThenDropped) {
            panic!("{} bug", self.name);
        }
    }
}

/// 유예 10초인 호스트. 서비스는 `(이름, 버그, 미리 정할 코드)`.
fn host(log: &Log, services: &[(&'static str, Bug, Option<u8>)], options: ServiceOptions) -> Host {
    let services: Vec<_> = services
        .iter()
        .map(|&(name, bug, code)| Service {
            name,
            bug,
            code,
            log: log.clone(),
        })
        .collect();
    Host::builder("panics")
        .content_root(empty_root("panics"))
        .env_vars(Vec::<(String, String)>::new())
        // 오류의 글은 기록할 때 만들어지므로 구독자를 켠다.
        .log_writer(std::io::sink)
        .configure_services(move |_, registry| {
            for service in services {
                registry.add_with(service, options);
            }
            Ok(())
        })
        .build()
        .expect("host builds")
}

fn assert_start_failed(result: Result<(), HostError>, cause: &str) {
    let error = result.expect_err("the start failed");
    assert!(matches!(&error, HostError::Start { service, .. } if service == "boom"));
    assert_eq!(error.exit_code(), 1);
    assert_eq!(error.source().expect("the cause").to_string(), cause);
}

#[tokio::test(start_paused = true)]
async fn a_panic_in_start_is_a_failed_start() {
    for bug in [Bug::StartCall, Bug::StartAwait] {
        let log = Log::default();
        let services = [
            ("a", Bug::None, None),
            ("b", Bug::None, None),
            ("boom", bug, None),
            ("never", Bug::None, None),
        ];

        let result = host(&log, &services, ServiceOptions::default())
            .run_until(std::future::pending())
            .await;

        assert_start_failed(result, "panicked: boom bug");
        let mut lines = log.lines();
        // 띄운 일은 바로 멈추라는 말을 듣는다. 앞 서비스의 멈춤과 순서를 정하지 않는다.
        let told = lines
            .iter()
            .position(|line| line == "boom's task told to stop");
        lines.remove(told.expect("the spawned task is told to stop"));
        assert_eq!(
            lines,
            ["start a", "start b", "start boom", "stop b", "stop a"]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_panic_in_start_does_not_change_the_exit_code_the_app_chose() {
    for bug in [Bug::StartCall, Bug::StartAwait] {
        let log = Log::default();
        let services = [("a", Bug::None, None), ("boom", bug, Some(76))];
        let host = host(&log, &services, ServiceOptions::default());
        let lifetime = host.lifetime();

        let result = host.run_until(std::future::pending()).await;

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(lifetime.exit_code(), 76);
        assert!(log.lines().contains(&"stop a".to_owned()));
    }
}

#[tokio::test(start_paused = true)]
async fn a_panic_in_stop_gives_the_turn_to_the_next_service() {
    for bug in [
        Bug::StopCall,
        Bug::StopAwait,
        Bug::ServiceDropped,
        Bug::StopBadError,
        Bug::StopBadPayload,
    ] {
        for code in [None, Some(76)] {
            let log = Log::default();
            let services = [
                ("a", Bug::None, None),
                ("boom", bug, None),
                ("c", Bug::None, code),
            ];
            let options = ServiceOptions::default().stop_timeout(Duration::from_secs(2));
            let host = host(&log, &services, options);
            let lifetime = host.lifetime();
            let began = Instant::now();

            let result = host.run_until(tokio::time::sleep(Duration::ZERO)).await;

            assert!(result.is_ok(), "{result:?}");
            assert_eq!(lifetime.exit_code(), code.unwrap_or(0));
            assert_eq!(log.lines()[3..], ["stop c", "stop boom", "stop a"]);
            assert!(began.elapsed() < Duration::from_secs(1));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_panic_in_stop_does_not_hide_why_the_host_stopped() {
    let log = Log::default();
    let services = [
        ("a", Bug::None, None),
        ("z", Bug::StopAwait, None),
        ("boom", Bug::StartErrThenDropped, None),
        ("never", Bug::ServiceDropped, None),
    ];

    let result = host(&log, &services, ServiceOptions::default())
        .run_until(std::future::pending())
        .await;

    assert_start_failed(result, "cannot start");
    assert_eq!(log.lines()[3..], ["stop z", "stop a"]);
}

#[tokio::test(start_paused = true)]
async fn a_start_that_panics_when_it_is_dropped_does_not_cut_the_stop() {
    let log = Log::default();
    let services = [("a", Bug::None, None), ("boom", Bug::StartDropped, None)];

    let result = host(&log, &services, ServiceOptions::default())
        .run_until(tokio::time::sleep(Duration::from_secs(1)))
        .await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        log.lines(),
        ["start a", "start boom", "stop boom", "stop a"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_panics_at_or_after_its_deadline_gives_the_turn_to_the_next_service() {
    for (bug, seconds) in [(Bug::StopDeadline, 2), (Bug::StopDropped, 3)] {
        let log = Log::default();
        let services = [("a", Bug::None, None), ("boom", bug, None)];
        let options = ServiceOptions::default().stop_timeout(Duration::from_secs(2));
        let began = Instant::now();

        let result = host(&log, &services, options).run_until(async {}).await;

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(log.lines()[2..], ["stop boom", "stop a"]);
        assert_eq!(began.elapsed().as_secs(), seconds);
    }
}

#[tokio::test(start_paused = true)]
async fn panics_after_the_grace_do_not_keep_the_others_from_stopping() {
    let log = Log::default();
    let services = [
        ("a", Bug::None, None),
        ("call", Bug::StopCall, None),
        ("await", Bug::StopDeadline, None),
        ("stuck", Bug::StopDropped, None),
    ];
    let began = Instant::now();

    let result = host(&log, &services, ServiceOptions::default())
        .run_until(async {})
        .await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        log.lines()[4..],
        ["stop stuck", "stop await", "stop call", "stop a"]
    );
    assert_eq!(began.elapsed().as_secs(), 11);
}

#[tokio::test(start_paused = true)]
async fn a_start_error_or_panic_value_that_panics_does_not_cut_the_stop() {
    for (bug, code) in [
        (Bug::StartBadError, None),
        (Bug::StartBadError, Some(76)),
        (Bug::StartBadPayload, None),
    ] {
        let log = Log::default();
        let services = [("a", Bug::None, None), ("boom", bug, code)];
        let host = host(&log, &services, ServiceOptions::default());
        let lifetime = host.lifetime();

        let result = host.run_until(std::future::pending()).await;

        match result {
            Ok(()) => assert_eq!(Some(lifetime.exit_code()), code),
            Err(error) => {
                assert!(matches!(&error, HostError::Start { .. }));
                assert_eq!(code, None);
                std::mem::forget(error); // 버리면 panic하는 오류다.
            }
        }
        assert_eq!(log.lines()[2..], ["stop a"]);
    }
}

#[tokio::test(start_paused = true)]
async fn an_ignored_task_error_that_panics_does_not_end_the_host() {
    let log = Log::default();
    let services = [("a", Bug::None, None), ("boom", Bug::TaskBadError, None)];
    let options = ServiceOptions::default().on_failure(host::OnFailure::Ignore);
    let began = Instant::now();

    let result = host(&log, &services, options)
        .run_until(tokio::time::sleep(Duration::from_secs(5)))
        .await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(log.lines()[2..], ["stop boom", "stop a"]);
    assert_eq!(began.elapsed().as_secs(), 5);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_run_while_it_stops_does_not_let_an_error_panic_out() {
    for bug in [Bug::TaskBadError, Bug::StartBadError] {
        let log = Log::default();
        let services = [("slow", Bug::StopDeadline, None), ("boom", bug, None)];
        let run =
            host(&log, &services, ServiceOptions::default()).run_until(std::future::pending());

        let result = tokio::time::timeout(Duration::from_secs(1), run).await;

        assert!(result.is_err(), "it was still stopping");
        assert!(log.lines().contains(&"stop slow".to_owned()));
    }
}
