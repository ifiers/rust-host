//! 호스트 시험: 시작·역순 멈춤, 유예, 실패 정책, 설정 계층, 잘못된 옵션이면 시작 거부.
//!
//! 시간은 tokio 시계 멈춤(`start_paused`)으로 돌려 유예 시험이 실제로 기다리지 않는다.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Log, empty_root};
use host::{
    BoxError, BoxFuture, CancellationToken, Host, HostError, HostedService, OnFailure, Options,
    ServiceOptions, StartContext, StopContext, background,
};
use serde::Deserialize;

/// 시작·멈춤을 적는 서비스. `fail_start`면 시작에 실패하고, `stop_takes`만큼 멈춤에 걸린다.
struct Probe {
    name: &'static str,
    log: Log,
    fail_start: bool,
    stop_takes: Option<Duration>,
}

impl Probe {
    fn new(name: &'static str, log: &Log) -> Self {
        Self {
            name,
            log: log.clone(),
            fail_start: false,
            stop_takes: None,
        }
    }
}

impl HostedService for Probe {
    fn name(&self) -> &str {
        self.name
    }

    fn start<'a>(&'a mut self, _cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            if self.fail_start {
                self.log.push(format!("start {} failed", self.name));
                return Err("port in use".into());
            }
            self.log.push(format!("start {}", self.name));
            Ok(())
        })
    }

    fn stop<'a>(&'a mut self, cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            if let Some(takes) = self.stop_takes {
                let deadline = cx.deadline();
                tokio::select! {
                    () = tokio::time::sleep(takes) => {}
                    () = deadline.cancelled() => {
                        self.log.push(format!("stop {} cut by deadline", self.name));
                        return Ok(());
                    }
                }
            }
            self.log.push(format!("stop {}", self.name));
            Ok(())
        })
    }
}

fn builder(name: &str) -> host::HostBuilder {
    Host::builder("test")
        .content_root(empty_root(name))
        .env_vars(Vec::<(String, String)>::new())
        .logging(false)
}

#[tokio::test(start_paused = true)]
async fn services_start_in_order_and_stop_in_reverse() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("order")
        .configure_services(move |_, services| {
            services
                .add(Probe::new("a", &l))
                .add(Probe::new("b", &l))
                .add(Probe::new("c", &l));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    assert_eq!(
        log.lines(),
        [
            "start a", "start b", "start c", "stop c", "stop b", "stop a"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_stops_the_started_ones_in_reverse_and_skips_the_rest() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("start-fails")
        .configure_services(move |_, services| {
            let mut broken = Probe::new("b", &l);
            broken.fail_start = true;
            services
                .add(Probe::new("a", &l))
                .add(broken)
                .add(Probe::new("c", &l));
            Ok(())
        })
        .build()
        .unwrap();

    let result = host.run_until(std::future::pending()).await;

    assert!(
        matches!(&result, Err(HostError::Start { service, .. }) if service == "b"),
        "{result:?}"
    );
    assert_eq!(log.lines(), ["start a", "start b failed", "stop a"]);
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_slow_stops_within_the_grace() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("grace-ok")
        .default_value("host.shutdown_timeout_secs", "5")
        .configure_services(move |_, services| {
            let mut slow = Probe::new("slow", &l);
            slow.stop_takes = Some(Duration::from_secs(2));
            services.add(slow);
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(async {}).await.unwrap();

    assert_eq!(log.lines(), ["start slow", "stop slow"]);
    assert_eq!(started.elapsed().as_secs(), 2);
}

#[tokio::test(start_paused = true)]
async fn shutdown_gives_up_after_the_grace_and_tells_the_service() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("grace-cut")
        .default_value("host.shutdown_timeout_secs", "3")
        .configure_services(move |_, services| {
            let mut stuck = Probe::new("stuck", &l);
            stuck.stop_takes = Some(Duration::from_secs(3600));
            services.add(stuck);
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(async {}).await.unwrap();

    assert_eq!(started.elapsed().as_secs(), 3, "returned at the grace");
    assert_eq!(log.lines(), ["start stuck", "stop stuck cut by deadline"]);
}

/// 서두르라는 신호(`deadline`)도 듣지 않는 서비스: 유예 + 1초 뒤에 기다리지 않고 돌아온다.
struct Deaf;

impl HostedService for Deaf {
    fn name(&self) -> &str {
        "deaf"
    }

    fn start<'a>(&'a mut self, _cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }

    fn stop<'a>(&'a mut self, _cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_service_deaf_to_the_deadline_is_abandoned_shortly_after_the_grace() {
    let host = builder("deaf")
        .default_value("host.shutdown_timeout_secs", "3")
        .configure_services(|_, services| {
            services.add(Deaf);
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(async {}).await.unwrap();

    assert_eq!(started.elapsed().as_secs(), 4, "grace + 1s to hurry");
}

#[tokio::test(start_paused = true)]
async fn a_failing_worker_with_stop_host_stops_the_host() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("fail-stop")
        .configure_services(move |_, services| {
            services.add(Probe::new("web", &l));
            services.add(background("pump", |_stopping| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Err::<(), BoxError>("db gone".into())
            }));
            Ok(())
        })
        .build()
        .unwrap();

    // 종료 신호는 오지 않는다: 실패만으로 멈춰야 한다.
    let result = host.run_until(std::future::pending()).await;

    assert!(
        matches!(&result, Err(HostError::ServiceFailed { service, error, .. }) if service == "pump" && error.to_string().contains("db gone")),
        "{result:?}"
    );
    assert_eq!(log.lines(), ["start web", "stop web"]);
}

#[tokio::test(start_paused = true)]
async fn a_panicking_worker_counts_as_a_failure() {
    let host = builder("panic")
        .configure_services(|_, services| {
            services.add(background("boom", |_stopping| async {
                tokio::task::yield_now().await;
                panic!("worker bug");
            }));
            Ok(())
        })
        .build()
        .unwrap();

    let result = host.run_until(std::future::pending()).await;

    assert!(
        matches!(&result, Err(HostError::ServiceFailed { error, .. }) if error.to_string().contains("panicked: worker bug")),
        "the failure carries the panic message: {result:?}"
    );
}

/// 버려지면 알린다.
struct TellOnDrop(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for TellOnDrop {
    fn drop(&mut self) {
        if let Some(tell) = self.0.take() {
            let _ = tell.send(());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn aborting_a_spawned_handle_stops_the_task_itself() {
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let host = builder("abort")
        .configure_services(move |_, services| {
            let mut guard = Some(TellOnDrop(Some(dropped_tx)));
            services.add(Custom::new("aborts", &Log::default(), move |cx| {
                let guard = guard.take();
                let handle = cx.spawn("forever", async move {
                    let _guard = guard;
                    std::future::pending().await
                });
                handle.abort();
                Box::pin(async { Ok(()) })
            }));
            Ok(())
        })
        .build()
        .unwrap();
    let run = tokio::spawn(host.run_until(async move {
        let _ = stop_rx.await;
    }));

    let dropped = tokio::time::timeout(Duration::from_secs(1), dropped_rx).await;

    assert!(
        matches!(dropped, Ok(Ok(()))),
        "the aborted task's future was dropped: {dropped:?}"
    );
    let _ = stop_tx.send(());
    run.await.unwrap().unwrap();
}

/// 버려지는 데 시간이 걸린다(큰 파일 닫기 등).
struct SlowDrop(Log);

impl Drop for SlowDrop {
    fn drop(&mut self) {
        std::thread::sleep(Duration::from_millis(200));
        self.0.push("cleaned up");
    }
}

// 버려지는 일과 기다리는 호스트가 서로 다른 스레드에 있어야 드러난다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_waits_until_an_aborted_task_is_cleaned_up() {
    let log = Log::default();
    let l = log.clone();
    let aborted = CancellationToken::new();
    let tell = aborted.clone();
    let host = builder("abort-cleanup")
        .configure_services(move |_, services| {
            let held = l.clone();
            services.add(Custom::new("aborts", &l, move |cx| {
                let (held, tell) = (SlowDrop(held.clone()), tell.clone());
                let (running_tx, running_rx) = tokio::sync::oneshot::channel();
                let handle = cx.spawn("forever", async move {
                    let _held = held;
                    let _ = running_tx.send(());
                    std::future::pending().await
                });
                Box::pin(async move {
                    running_rx.await?;
                    handle.abort();
                    tell.cancel();
                    Ok(())
                })
            }));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(aborted.cancelled_owned()).await.unwrap();

    assert!(
        log.lines().contains(&"cleaned up".to_owned()),
        "returned before the aborted task was gone: {:?}",
        log.lines()
    );
}

#[tokio::test(start_paused = true)]
async fn an_ignored_failure_keeps_the_host_running_until_shutdown() {
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let host = builder("fail-ignore")
        .configure_services(|_, services| {
            services.add_with(
                background("extra", |_stopping| async {
                    Err::<(), BoxError>("not important".into())
                }),
                OnFailure::Ignore,
            );
            Ok(())
        })
        .build()
        .unwrap();
    let run = tokio::spawn(host.run_until(async {
        let _ = stop_rx.await;
    }));

    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !run.is_finished(),
        "host kept running after an ignored failure"
    );
    stop_tx.send(()).unwrap();

    assert!(run.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn background_workers_see_the_stopping_token() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("token")
        .configure_services(move |_, services| {
            services.add(background("loop", move |stopping| async move {
                stopping.cancelled().await;
                l.push("worker saw stopping");
                Ok(())
            }));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    assert_eq!(log.lines(), ["worker saw stopping"]);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_run_tells_the_workers_to_stop() {
    // `timeout`이나 `select!`로 감싼 `run_until`이 버려져도 워커가 모르고 계속 돌지 않는다.
    let log = Log::default();
    let l = log.clone();
    let host = builder("dropped-run")
        .configure_services(move |_, services| {
            for _ in 0..2 {
                let l = l.clone();
                services.add(background("loop", move |stopping| async move {
                    stopping.cancelled().await;
                    l.push("worker saw stopping");
                    Ok(())
                }));
            }
            Ok(())
        })
        .build()
        .unwrap();

    let run = host.run_until(std::future::pending());
    tokio::time::timeout(Duration::from_secs(1), run)
        .await
        .expect_err("nothing stops the host");
    tokio::time::sleep(Duration::from_secs(1)).await;

    assert_eq!(log.lines(), ["worker saw stopping", "worker saw stopping"]);
}

#[tokio::test(start_paused = true)]
async fn stop_application_stops_like_a_signal() {
    let host = builder("lifetime").build().unwrap();
    let lifetime = host.lifetime();
    let run = tokio::spawn(host.run_until(std::future::pending()));

    lifetime.stop_application();

    assert!(run.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn the_app_can_stop_with_a_reason_and_an_exit_code() {
    // 첫 요청이 이긴다: 다시 띄우기(76)를 요청한 뒤 들어온 멈춤 요청은 종료 코드를 바꾸지 않는다.
    let host = builder("exit-code").build().unwrap();
    let lifetime = host.lifetime();
    assert_eq!(lifetime.exit_code(), 0, "no stop requested yet");
    let run = tokio::spawn(host.run_until(std::future::pending()));

    lifetime.stop_with("restart requested", 76);
    lifetime.stop_application();

    assert!(run.await.unwrap().is_ok());
    assert_eq!(lifetime.exit_code(), 76);
}

#[tokio::test(start_paused = true)]
async fn a_stop_request_after_a_signal_does_not_change_the_exit_code() {
    // 신호로 멈추는 중에 일이 끝난 워커가 `stop_with`를 불러도 종료 코드는 0이다.
    let log = Log::default();
    let l = log.clone();
    let host = builder("signal-then-request")
        .configure_services(move |_, services| {
            let asked = l.clone();
            services.add(Custom::new("worker", &l, move |cx| {
                let (stopping, lifetime, asked) = (cx.stopping(), cx.lifetime(), asked.clone());
                cx.spawn("work", async move {
                    stopping.cancelled().await;
                    lifetime.stop_with("worker done", 76);
                    asked.push("asked to stop");
                    Ok(())
                });
                Box::pin(async { Ok(()) })
            }));
            Ok(())
        })
        .build()
        .unwrap();
    let lifetime = host.lifetime();

    host.run_until(async {}).await.unwrap();

    assert!(log.lines().contains(&"asked to stop".to_owned()));
    assert_eq!(lifetime.exit_code(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stop_request_after_a_failed_start_does_not_change_the_exit_code() {
    let log = Log::default();
    let host = builder("failed-start-then-request")
        .configure_services(move |_, services| {
            let mut broken = Probe::new("broken", &log);
            broken.fail_start = true;
            services.add(broken);
            Ok(())
        })
        .build()
        .unwrap();
    let lifetime = host.lifetime();

    host.run_until(std::future::pending())
        .await
        .expect_err("start fails");
    lifetime.stop_with("too late", 76);

    assert_eq!(lifetime.exit_code(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_service_over_its_own_stop_deadline_is_left_and_the_next_one_stops() {
    // 등록 a → deaf(마감 2초). 멈춤은 역순이라 deaf가 먼저다. deaf가 마감(2초)과 서두를 시간(1초)을
    // 넘기면 기록하고 a로 넘어간다. 전체 유예(30초)까지 기다리지 않는다.
    let log = Log::default();
    let l = log.clone();
    let host = builder("own-deadline")
        .default_value("host.shutdown_timeout_secs", "30")
        .configure_services(move |_, services| {
            services.add(Probe::new("a", &l));
            services.add_with(
                Deaf,
                ServiceOptions::default().stop_timeout(Duration::from_secs(2)),
            );
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(async {}).await.unwrap();

    assert_eq!(started.elapsed().as_secs(), 3, "own deadline + hurry");
    assert_eq!(log.lines(), ["start a", "stop a"]);
}

#[tokio::test(start_paused = true)]
async fn a_service_stop_deadline_tells_that_service_to_hurry() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("own-deadline-hurry")
        .default_value("host.shutdown_timeout_secs", "30")
        .configure_services(move |_, services| {
            let mut slow = Probe::new("slow", &l);
            slow.stop_takes = Some(Duration::from_secs(3600));
            services.add_with(
                slow,
                ServiceOptions::from(OnFailure::Ignore).stop_timeout(Duration::from_secs(2)),
            );
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(async {}).await.unwrap();

    assert_eq!(started.elapsed().as_secs(), 2);
    assert_eq!(log.lines(), ["start slow", "stop slow cut by deadline"]);
}

// ---- 멈추는 순서 ----

/// 시험이 시작한 때부터 지난 초를 붙여 적는다.
#[derive(Clone)]
struct Clock(Log, tokio::time::Instant);

impl Clock {
    fn new() -> Self {
        Self(Log::default(), tokio::time::Instant::now())
    }
    fn push(&self, line: &str) {
        self.0
            .push(format!("{}s {line}", self.1.elapsed().as_secs()));
    }
}

/// 멈추라는 말을 듣고 1초 뒤에 끝나는 워커.
fn takes_a_second(name: &'static str, clock: &Clock) -> impl HostedService + use<> {
    let clock = clock.clone();
    background(name, move |stopping| async move {
        stopping.cancelled().await;
        clock.push(&format!("{name} told"));
        tokio::time::sleep(Duration::from_secs(1)).await;
        clock.push(&format!("{name} done"));
        Ok(())
    })
}

/// 멈출 때 마지막 요청을 2초에 걸쳐 마치며 일을 하나 더 넣는 수신기.
struct Receiver {
    clock: Clock,
    jobs: tokio::sync::mpsc::Sender<&'static str>,
}

impl HostedService for Receiver {
    fn name(&self) -> &str {
        "receiver"
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            self.jobs.send("last job").await?;
            self.clock.push("receiver done");
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn the_delivery_worker_handles_what_the_receiver_takes_in_while_stopping() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("receiver-then-delivery")
        .configure_services(move |_, services| {
            let (jobs, mut queue) = tokio::sync::mpsc::channel(8);
            let delivery = c.clone();
            services.add(background("delivery", move |stopping| async move {
                loop {
                    tokio::select! {
                        biased;
                        Some(job) = queue.recv() => delivery.push(job),
                        () = stopping.cancelled() => return Ok(()),
                    }
                }
            }));
            services.add(Receiver { clock: c, jobs });
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    assert_eq!(clock.0.lines(), ["2s receiver done", "2s last job"]);
}

#[tokio::test(start_paused = true)]
async fn background_workers_stop_one_after_another_in_reverse() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("workers-in-reverse")
        .configure_services(move |_, services| {
            services
                .add(takes_a_second("a", &c))
                .add(takes_a_second("b", &c));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    assert_eq!(
        clock.0.lines(),
        ["0s b told", "1s b done", "1s a told", "2s a done"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_service_over_its_own_deadline_gives_the_turn_to_the_next_one() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("turn-after-own-deadline")
        .default_value("host.shutdown_timeout_secs", "30")
        .configure_services(move |_, services| {
            services.add(takes_a_second("a", &c)).add_with(
                Deaf,
                ServiceOptions::default().stop_timeout(Duration::from_secs(2)),
            );
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    // 자기 마감 2초 + 서두를 시간 1초 뒤에 차례가 온다.
    assert_eq!(clock.0.lines(), ["3s a told", "4s a done"]);
}

#[tokio::test(start_paused = true)]
async fn when_the_grace_is_over_everyone_still_waiting_is_told_to_stop() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("grace-tells-everyone")
        .default_value("host.shutdown_timeout_secs", "3")
        .configure_services(move |_, services| {
            for name in ["a", "b"] {
                let clock = c.clone();
                services.add(background(name, move |stopping| async move {
                    stopping.cancelled().await;
                    clock.push(&format!("{name} told"));
                    Ok(())
                }));
            }
            services.add(Deaf);
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    let mut lines = clock.0.lines();
    lines.sort();
    assert_eq!(lines, ["3s a told", "3s b told"]);
    assert_eq!(clock.1.elapsed().as_secs(), 4, "grace + 1s to hurry");
}

#[tokio::test(start_paused = true)]
async fn a_background_worker_gets_the_extra_second_after_its_own_deadline() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("worker-hurries")
        .default_value("host.shutdown_timeout_secs", "30")
        .configure_services(move |_, services| {
            services.add(takes_a_second("a", &c));
            services.add_with(
                background("b", move |stopping| async move {
                    stopping.cancelled().await;
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                    c.push("b done");
                    Ok(())
                }),
                ServiceOptions::default().stop_timeout(Duration::from_secs(2)),
            );
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    assert_eq!(clock.0.lines(), ["2s b done", "2s a told", "3s a done"]);
}

#[tokio::test(start_paused = true)]
async fn when_the_grace_is_over_a_stuck_service_does_not_keep_the_others_from_stopping() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("grace-stops-everyone")
        .default_value("host.shutdown_timeout_secs", "3")
        .configure_services(move |_, services| {
            services
                .add(Probe::new("a", &l))
                .add(Probe::new("b", &l))
                .add(background("stuck", |_| std::future::pending()))
                .add(Deaf);
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(async {}).await.unwrap();

    assert_eq!(log.lines(), ["start a", "start b", "stop b", "stop a"]);
    assert_eq!(started.elapsed().as_secs(), 4, "grace + 1s to hurry");
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_stops_the_started_workers_one_after_another() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("failed-start-in-reverse")
        .configure_services(move |_, services| {
            services
                .add(takes_a_second("a", &c))
                .add(takes_a_second("b", &c))
                .add(Custom::new("broken", &Log::default(), move |cx| {
                    // 시작하지 못한 서비스는 `stop`이 불리지 않는다. 띄운 일은 바로 멈추라는 말을 듣는다.
                    let (stopping, clock) = (cx.stopping(), c.clone());
                    cx.spawn("helper", async move {
                        stopping.cancelled().await;
                        clock.push("broken/helper told");
                        Ok(())
                    });
                    Box::pin(async {
                        tokio::task::yield_now().await;
                        Err("port in use".into())
                    })
                }));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(std::future::pending())
        .await
        .expect_err("start fails");

    let mut lines = clock.0.lines();
    lines[..2].sort(); // 같은 순간에 듣는다
    assert_eq!(
        lines,
        [
            "0s b told",
            "0s broken/helper told",
            "1s b done",
            "1s a told",
            "2s a done"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_signal_during_a_start_stops_the_started_workers_one_after_another() {
    let clock = Clock::new();
    let c = clock.clone();
    let host = builder("signal-in-start-in-reverse")
        .configure_services(move |_, services| {
            services
                .add(takes_a_second("a", &c))
                .add(takes_a_second("b", &c))
                .add(Custom::slow("slow", &Log::default()));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(tokio::time::sleep(Duration::from_secs(5)))
        .await
        .unwrap();

    assert_eq!(
        clock.0.lines(),
        ["5s b told", "6s b done", "6s a told", "7s a done"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_worker_failing_while_it_waits_for_its_turn_follows_the_late_failure_rule() {
    for (code, fails) in [(0, true), (76, false)] {
        let clock = Clock::new();
        let c = clock.clone();
        let host = builder("fails-before-its-turn")
            .configure_services(move |_, services| {
                services.add(takes_a_second("a", &c));
                services.add(background("fails", |_| async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Err("db gone".into())
                }));
                let mut slow = Probe::new("slow", &Log::default());
                slow.stop_takes = Some(Duration::from_secs(2));
                services.add(slow);
                Ok(())
            })
            .build()
            .unwrap();
        let lifetime = host.lifetime();

        let (result, ()) = tokio::join!(host.run_until(std::future::pending()), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            lifetime.stop_with("app is done", code);
        });

        assert_eq!(result.is_err(), fails, "code {code}: {result:?}");
        assert_eq!(lifetime.exit_code(), code);
        // 실패해도 남은 것은 차례대로 멈춘다.
        assert_eq!(clock.0.lines(), ["3s a told", "4s a done"]);
    }
}

// ---- 설정 ----

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
struct Sample {
    name: String,
    port: u16,
    from_file: String,
    from_env_file: String,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            name: "serde-default".into(),
            port: 1,
            from_file: String::new(),
            from_env_file: String::new(),
        }
    }
}

impl Options for Sample {
    const SECTION: &'static str = "sample";

    fn validate(&self) -> Result<(), String> {
        if self.port == 0 {
            return Err("port must not be 0".into());
        }
        Ok(())
    }
}

fn read_sample(
    root: PathBuf,
    env: &[(&str, &str)],
    args: &[&str],
) -> Result<(Sample, String), HostError> {
    let seen = Arc::new(Mutex::new(None));
    let s = seen.clone();
    Host::builder("test")
        .content_root(root)
        .env_vars(env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        .logging(false)
        .args(args.iter().copied())
        .default_value("sample.name", "builder-default")
        .configure_services(move |cx, _| {
            let sample: Sample = cx.options()?;
            *s.lock().expect("lock") = Some((sample, cx.environment().name().to_owned()));
            Ok(())
        })
        .build()?;
    let value = seen.lock().expect("lock").take().expect("configure ran");
    Ok(value)
}

#[test]
fn well_known_environment_names_are_spelled_like_their_files() {
    // 파일 이름은 `appsettings.Development.json`이다. 대소문자를 가리는 파일 시스템(Linux)에서도
    // 소문자로 준 환경 이름이 그 파일을 찾게 이름을 맞춘다.
    for (given, expected) in [
        ("development", "Development"),
        ("STAGING", "Staging"),
        ("production", "Production"),
        ("qa", "qa"),
    ] {
        let flag = format!("--environment={given}");
        let (_, environment) = read_sample(empty_root("env-name"), &[], &[&flag]).unwrap();
        assert_eq!(environment, expected, "{given}");
    }
}

#[test]
fn registration_sees_the_environment_and_single_settings() {
    let root = empty_root("context");
    std::fs::write(
        root.join("appsettings.json"),
        r#"{ "sample": { "name": "file", "port": 10, "list": ["a"] } }"#,
    )
    .unwrap();
    for (name, development, production) in [
        ("development", true, false),
        ("Production", false, true),
        ("qa", false, false),
    ] {
        builder("context")
            .content_root(root.clone())
            .args([format!("--environment={name}")])
            .configure_services(move |cx, _| {
                assert_eq!(cx.environment().is_development(), development, "{name}");
                assert_eq!(cx.environment().is_production(), production, "{name}");
                assert_eq!(cx.get_string("sample.name").as_deref(), Some("file"));
                assert_eq!(cx.get_string("sample.port").as_deref(), Some("10"));
                for key in ["sample", "sample.list", "sample.none", "sample..name", ""] {
                    assert_eq!(cx.get_string(key), None, "{key:?}");
                }
                Ok(())
            })
            .build()
            .unwrap();
    }
}

/// Windows에서는 링크를 만드는 데 권한이 필요해 Unix에서만 본다.
#[cfg(unix)]
#[test]
fn a_settings_file_that_is_a_broken_link_refuses_to_start() {
    let root = empty_root("broken-link");
    std::os::unix::fs::symlink(root.join("missing.json"), root.join("appsettings.json")).unwrap();
    let error = builder("broken-link").content_root(root).build().err();
    let error = error.expect("must refuse");
    assert_eq!(error.exit_code(), 2);
    assert!(error.to_string().contains("appsettings.json"), "{error}");
}

#[test]
fn layers_apply_in_order_default_file_environment_file_env_vars_command_line() {
    let root = empty_root("layers");
    std::fs::write(
        root.join("appsettings.json"),
        r#"{ "sample": { "name": "file", "port": 10, "from_file": "yes" } }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("appsettings.Development.json"),
        r#"{ "sample": { "name": "env-file", "port": 20, "from_env_file": "yes" } }"#,
    )
    .unwrap();

    // 기본값만
    let (only_default, environment) = read_sample(empty_root("layers-none"), &[], &[]).unwrap();
    assert_eq!(only_default.name, "builder-default");
    assert_eq!(environment, "Production");

    // 파일 → 환경별 파일(환경 이름은 APP_ENVIRONMENT) → 환경 변수 → 명령줄
    let env = [
        ("APP_ENVIRONMENT", "Development"),
        ("APP__SAMPLE__PORT", "30"),
        ("APP__SAMPLE__NAME", "env-var"),
    ];
    let (layered, environment) = read_sample(
        root.clone(),
        &env,
        &["--sample.name=cli", "--sample.port", "40"],
    )
    .unwrap();
    assert_eq!(environment, "Development");
    assert_eq!(
        layered,
        Sample {
            name: "cli".into(),
            port: 40,
            from_file: "yes".into(),
            from_env_file: "yes".into(),
        }
    );

    // 명령줄이 없으면 환경 변수가 이긴다
    let (env_wins, _) = read_sample(root.clone(), &env, &[]).unwrap();
    assert_eq!((env_wins.name.as_str(), env_wins.port), ("env-var", 30));

    // 환경 이름이 다르면 환경별 파일은 읽지 않는다
    let (production, _) = read_sample(root, &[], &["--environment=Production"]).unwrap();
    assert_eq!((production.name.as_str(), production.port), ("file", 10));
    assert_eq!(production.from_env_file, "");
}

#[test]
fn the_environment_variable_is_found_in_any_case_like_the_settings() {
    for name in ["APP_ENVIRONMENT", "app_environment", "App_Environment"] {
        let (_, environment) =
            read_sample(empty_root("env-case"), &[(name, "Staging")], &[]).unwrap();
        assert_eq!(environment, "Staging", "{name}");
    }
}

#[test]
fn of_names_that_differ_only_in_case_the_upper_case_one_wins() {
    // Linux에서는 둘 다 있을 수 있다. 해시 순서에 맡기면 실행마다 달라지므로 여러 번 본다.
    for _ in 0..32 {
        let (sample, environment) = read_sample(
            empty_root("env-case-twice"),
            &[
                ("app_environment", "Development"),
                ("APP_ENVIRONMENT", "Staging"),
                ("app__sample__port", "1"),
                ("APP__SAMPLE__PORT", "2"),
            ],
            &[],
        )
        .unwrap();
        assert_eq!((environment.as_str(), sample.port), ("Staging", 2));
    }
}

#[test]
fn invalid_options_refuse_to_start_with_exit_code_2() {
    let root = empty_root("invalid");

    let zero = read_sample(root.clone(), &[], &["--sample.port=0"]).unwrap_err();
    let not_a_number = read_sample(root.clone(), &[], &["--sample.port=lots"]).unwrap_err();
    let unknown_key = read_sample(root.clone(), &[], &["--sample.colour=red"]).unwrap_err();
    let stray = read_sample(root.clone(), &[], &["oops"]).unwrap_err();
    let bad_grace = Host::builder("test")
        .content_root(root)
        .env_vars(Vec::<(String, String)>::new())
        .logging(false)
        .args(["--host.shutdown_timeout_secs=0"])
        .build()
        .err()
        .unwrap();

    for error in [&zero, &not_a_number, &unknown_key, &stray, &bad_grace] {
        assert_eq!(error.exit_code(), 2, "{error}");
    }
    assert!(zero.to_string().contains("port must not be 0"), "{zero}");
    assert!(matches!(
        unknown_key,
        HostError::Options {
            section: "sample",
            ..
        }
    ));
}

/// 필드가 빠진 것과 섹션이 없는 것을 가르는지 본다.
#[derive(Debug, Deserialize)]
struct Nested {
    #[serde(default)]
    _port: u16,
    _tls: Option<Tls>,
}

#[derive(Debug, Deserialize)]
struct Tls {
    _cert: String,
    _key: String,
}

impl Options for Nested {
    const SECTION: &'static str = "nested";
}

#[test]
fn a_missing_field_is_an_error_even_inside_an_optional_group() {
    // 필드 하나가 빠졌다고 섹션이 없는 것처럼 다루면, 적은 값이 모두 조용히 기본값이 된다.
    let error = builder("missing-field")
        .args(["--nested._port=7", "--nested._tls._cert=a.pem"])
        .configure_services(|cx, _| cx.options::<Nested>().map(|_| ()))
        .build()
        .err()
        .expect("the key is missing");

    assert_eq!(error.exit_code(), 2);
    assert!(error.to_string().contains("_key"), "{error}");
}

fn build_with_file(name: &str, json: &str) -> Result<Host, HostError> {
    let root = empty_root(name);
    std::fs::write(root.join("appsettings.json"), json).unwrap();
    builder(name).content_root(root).build()
}

#[test]
fn the_grace_must_be_a_whole_number() {
    // `config`는 `true`와 `on`을 1로, 2.7을 3으로 바꾼다. 그대로 두면 유예가 조용히 달라진다.
    for value in ["true", "on", "1.9", "-1", "5s", ""] {
        let error = builder("grace-value")
            .args([format!("--host.shutdown_timeout_secs={value}")])
            .build()
            .err()
            .unwrap_or_else(|| panic!("{value:?}"));
        assert_eq!(error.exit_code(), 2, "{value:?}");
    }
    for value in ["true", "2.7", "-1", "null"] {
        let json = format!(r#"{{ "host": {{ "shutdown_timeout_secs": {value} }} }}"#);
        let error = build_with_file("grace-json", &json)
            .err()
            .unwrap_or_else(|| panic!("{value}"));
        assert_eq!(error.exit_code(), 2, "{value}");
    }
    for value in ["7", r#""7""#] {
        let json = format!(r#"{{ "host": {{ "shutdown_timeout_secs": {value} }} }}"#);
        let host = build_with_file("grace-json", &json).unwrap();
        assert_eq!(host.shutdown_timeout(), Duration::from_secs(7));
    }
}

#[test]
fn a_section_spelled_in_another_case_refuses_to_start() {
    // .NET의 `appsettings.json`은 `"Logging"`이라고 적는다. 그대로 옮기면 섹션이 통째로 무시된다.
    for json in [
        r#"{ "Logging": { "level": "debug" } }"#,
        r#"{ "HOST": { "shutdown_timeout_secs": 7 } }"#,
    ] {
        let error = build_with_file("section-case", json).err().expect(json);
        assert!(matches!(&error, HostError::Options { .. }), "{error}");
    }
}

#[test]
fn the_host_sections_refuse_keys_they_do_not_know() {
    // `builder`는 `.logging(false)`다. 구독자를 켜지 않아도 섹션의 키는 본다.
    for json in [
        r#"{ "host": { "name": "app" } }"#,
        r#"{ "logging": { "file": "app.log" } }"#,
    ] {
        let error = build_with_file("host-keys", json).err().expect(json);
        assert!(matches!(&error, HostError::Options { .. }), "{error}");
    }
}

#[test]
fn a_number_outside_the_range_of_its_field_refuses_to_start() {
    let json = r#"{ "sample": { "port": 70000 } }"#;
    let root = empty_root("out-of-range");
    std::fs::write(root.join("appsettings.json"), json).unwrap();
    let from_file = read_sample(root, &[], &[]);
    let root = empty_root("out-of-range-text");
    let too_big = read_sample(root.clone(), &[], &["--sample.port=70000"]);
    let negative = read_sample(root, &[], &["--sample.port=-1"]);

    for result in [from_file, too_big, negative] {
        assert!(
            matches!(&result, Err(HostError::Options { .. })),
            "{result:?}"
        );
    }
}

#[test]
fn an_array_index_too_large_to_fill_refuses_to_start() {
    // `config`는 그 자리까지 배열을 늘린다. 그대로 두면 `Err` 대신 panic하거나 메모리가 바닥난다.
    // 마지막 것은 `isize`를 넘어 `config`가 키로 읽지 못한다. 파일에서는 그런 키를 조용히 무시한다.
    for index in ["10000", "9223372036854775806", "9223372036854775808"] {
        let key = format!("list[{index}]");
        let from_args = builder("index-large").args([format!("--{key}=a")]).build();
        let from_defaults = builder("index-large").default_value(&key, "a").build();
        let from_env = builder("index-large")
            .env_vars([(format!("APP__LIST[{index}]"), "a".to_owned())])
            .build();
        let from_file = build_with_file("index-large-file", &format!(r#"{{ "{key}": "a" }}"#));
        for result in [from_args, from_defaults, from_env, from_file] {
            let error = result.err().expect(index);
            assert!(matches!(&error, HostError::Config(_)), "{error}");
        }
    }
    builder("index-large")
        .args(["--list[9999]=a"])
        .build()
        .expect("the last place allowed");
}

#[test]
fn a_section_that_is_not_an_object_refuses_to_start() {
    // serde는 배열을 필드 순서대로 받는다. 그대로 두면 `[]`는 기본값, `[60]`은 유예 60초가 된다.
    for json in [
        r#"{ "host": [] }"#,
        r#"{ "host": [60] }"#,
        r#"{ "logging": [] }"#,
        r#"{ "host": null }"#,
        r#"{ "host": "60" }"#,
    ] {
        let error = build_with_file("section-shape", json).err().expect(json);
        assert!(matches!(&error, HostError::Options { .. }), "{error}");
    }
    let from_args = builder("section-shape").args(["--host[0]=60"]).build();
    assert!(matches!(from_args, Err(HostError::Options { .. })));
    // 섹션 `app.db`의 바깥도 섹션이어야 한다.
    let nested = builder("section-shape")
        .args(["--app=x"])
        .configure_services(|cx, _| cx.options::<Database>().map(drop))
        .build();
    assert!(matches!(nested, Err(HostError::Options { .. })));
}

#[test]
fn a_key_that_is_not_a_path_refuses_to_start() {
    let from_args = builder("bad-key").args(["--a.=1"]).build();
    let from_defaults = builder("bad-key").default_value("a.", "1").build();
    for result in [from_args, from_defaults] {
        let error = result.err().expect("the key cannot be read");
        assert!(matches!(&error, HostError::Config(_)), "{error}");
    }
}

/// 섹션 안의 섹션을 읽는 옵션.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Database {
    url: String,
}

impl Options for Database {
    const SECTION: &'static str = "app.db";
}

#[test]
fn a_nested_section_spelled_in_another_case_refuses_to_start() {
    let read = |json: &str| {
        let root = empty_root("nested-section");
        std::fs::write(root.join("appsettings.json"), json).unwrap();
        let url = Arc::new(Mutex::new(String::new()));
        let seen = url.clone();
        builder("nested-section-builder")
            .content_root(root)
            .configure_services(move |cx, _| {
                *seen.lock().unwrap() = cx.options::<Database>()?.url;
                Ok(())
            })
            .build()
            .map(|_| url.lock().unwrap().clone())
    };

    assert_eq!(read(r#"{ "app": { "db": { "url": "x" } } }"#).unwrap(), "x");
    for json in [
        r#"{ "App": { "db": { "url": "x" } } }"#,
        r#"{ "app": { "DB": { "url": "x" } } }"#,
    ] {
        let error = read(json).expect_err(json);
        assert!(matches!(&error, HostError::Options { .. }), "{error}");
    }
}

#[test]
fn a_blank_environment_name_refuses_to_start() {
    for name in ["", " ", "Development "] {
        let from_args = read_sample(
            empty_root("env-blank"),
            &[],
            &[&format!("--environment={name}")],
        );
        let from_env = read_sample(empty_root("env-blank"), &[("APP_ENVIRONMENT", name)], &[]);
        for result in [from_args, from_env] {
            assert!(
                matches!(&result, Err(HostError::Config(why)) if why.contains("environment")),
                "{name:?}: {result:?}"
            );
        }
    }
}

#[test]
fn the_environment_name_written_like_a_setting_refuses_to_start() {
    // 밑줄이 둘이면 설정 키가 되어, 환경 이름은 조용히 `Production`으로 남는다.
    let result = read_sample(
        empty_root("env-two-underscores"),
        &[("APP__ENVIRONMENT", "Development")],
        &[],
    );

    assert!(
        matches!(&result, Err(HostError::Config(why)) if why.contains("APP_ENVIRONMENT")),
        "{result:?}"
    );
}

#[test]
fn a_dotted_key_next_to_its_section_in_a_file_refuses_to_start() {
    // `config`는 파일의 맨 위 키도 경로로 읽는다.
    let error = build_with_file("overlap-file", r#"{ "a": { "b": 1 }, "a.b": 2 }"#)
        .err()
        .expect("the keys overlap");

    assert!(
        matches!(&error, HostError::Config(why) if why.contains("cannot both be set")),
        "{error}"
    );
}

#[test]
fn a_settings_file_that_cannot_be_read_refuses_to_start() {
    // 권한이나 잠금으로 못 읽는 것을 대신해, 어느 플랫폼에서나 읽을 수 없는 폴더를 둔다.
    for file in ["appsettings.json", "appsettings.Production.json"] {
        let root = empty_root("unreadable");
        std::fs::create_dir(root.join(file)).unwrap();

        let error = builder("unreadable")
            .content_root(root)
            .build()
            .err()
            .expect(file);

        assert!(
            matches!(&error, HostError::Config(why) if why.contains(file)),
            "{error}"
        );
    }
}

#[test]
fn a_settings_file_that_is_not_utf8_refuses_to_start() {
    // `config`는 틀린 바이트를 U+FFFD로 바꾼다. 그대로 두면 깨진 값으로 시작한다.
    let root = empty_root("not-utf8");
    let mut json = br#"{ "sample": { "name": ""#.to_vec();
    json.extend([0xC7, 0xD1, 0xB1, 0xDB]); // CP949로 적은 "한글"
    json.extend(br#"" } }"#);
    std::fs::write(root.join("appsettings.json"), json).unwrap();

    let result = read_sample(root, &[], &[]);

    assert!(
        matches!(&result, Err(HostError::Config(why)) if why.contains("appsettings.json") && why.contains("UTF-8")),
        "{result:?}"
    );
}

#[test]
fn a_content_root_that_does_not_exist_refuses_to_start() {
    let missing = empty_root("no-root").join("typo");

    let error = builder("no-root")
        .content_root(missing)
        .build()
        .err()
        .expect("the folder is missing");

    assert!(
        matches!(&error, HostError::Config(why) if why.contains("typo")),
        "{error}"
    );
}

#[test]
fn a_key_set_as_both_a_value_and_a_section_refuses_to_start() {
    // 한 계층 안에서는 어느 쪽이 남을지 해시 순서에 달려, 실행마다 시작하거나 거부하게 된다.
    let from_args = builder("overlap-args").args(["--a=1", "--a.b=2"]);
    let from_env = builder("overlap-env").env_vars([("APP__A", "1"), ("APP__A__B__C", "2")]);
    let from_index = builder("overlap-index").args(["--a=1", "--a[0].b=2"]);
    let list_and_section = builder("overlap-list").args(["--a[0]=1", "--a.b=2"]);
    let from_defaults = builder("overlap-defaults")
        .default_value("a.b", "1")
        .default_value("a", "2");
    for builder in [
        from_args,
        from_env,
        from_index,
        list_and_section,
        from_defaults,
    ] {
        let error = builder.build().err().expect("the keys overlap");
        assert!(
            matches!(&error, HostError::Config(why) if why.contains("`a") && why.contains("cannot both be set")),
            "{error}"
        );
    }
    // 이름이 겹쳐 보일 뿐인 키와, 계층이 다른 것은 받는다.
    builder("overlap-none")
        .args(["--a=1", "--ab.c=2", "--list[0]=1", "--list[1]=2"])
        .env_vars([("APP__A__B", "3")])
        .build()
        .expect("no overlap within a layer");
}

#[test]
fn a_key_written_twice_in_one_object_refuses_to_start() {
    for (json, key) in [
        (
            r#"{ "host": { "shutdown_timeout_secs": 60 }, "host": {} }"#,
            "host",
        ),
        (r#"{ "a": [{ "b": { "c": 1, "c": 1 } }] }"#, "c"),
        (r#"{ "a": 1, "\u0061": 2 }"#, "a"),
    ] {
        let error = build_with_file("key-twice", json).err().expect(json);
        assert_eq!(error.exit_code(), 2, "{json}");
        let text = error.to_string();
        assert!(text.contains("appsettings.json"), "{text}");
        assert!(
            text.contains(&format!("{key:?} is written twice")),
            "{text}"
        );
    }
    build_with_file(
        "key-once",
        r#"{ "a": { "b": [1, -1, 1.5, true, null, "x"] }, "c": { "b": {} } }"#,
    )
    .expect("the same name in different objects is fine");
    build_with_file("bom", "\u{feff}{ \"a\": 1 }").expect("a byte order mark is fine");
}

#[test]
fn an_environment_name_where_it_is_not_read_refuses_to_start() {
    let from_default = builder("env-default").default_value("Environment", "Development");
    for result in [
        build_with_file("env-in-file", r#"{ "environment": "Development" }"#),
        build_with_file("env-in-file-case", r#"{ "Environment": "Development" }"#),
        from_default.build(),
    ] {
        let error = result.err().expect("must refuse");
        assert_eq!(error.exit_code(), 2, "{error}");
        assert!(error.to_string().contains("APP_ENVIRONMENT"), "{error}");
    }
    // 앱이 같은 이름의 섹션을 두는 것은 된다.
    build_with_file("env-section", r#"{ "environment": { "city": "Seoul" } }"#).expect("a section");
}

/// 대소문자를 가리지 않는 파일 시스템에서는 그 파일을 읽는다.
#[cfg(target_os = "linux")]
#[test]
fn a_settings_file_that_differs_only_in_case_refuses_to_start() {
    for file in ["appsettings.production.json", "AppSettings.json"] {
        let root = empty_root("file-case");
        std::fs::write(root.join(file), "{}").expect("write");
        let error = builder("file-case").content_root(root).build().err();
        let error = error.expect("must refuse");
        assert_eq!(error.exit_code(), 2, "{error}");
        assert!(error.to_string().contains(file), "{error}");
    }
}

#[test]
fn the_environment_name_does_not_overlap_an_environment_section() {
    builder("env-and-section")
        .args(["--environment=Staging", "--environment.city=Seoul"])
        .build()
        .expect("the name is not a setting");
}

#[test]
fn an_environment_variable_that_is_not_a_key_refuses_to_start() {
    for name in [
        "APP__SAMPLE__PORT__",
        "APP__SAMPLE____PORT",
        "APP____SAMPLE",
        "APP__",
        "APP__SAMPLE PORT",
    ] {
        let result = builder("env-not-a-key").env_vars([(name, "1")]).build();
        let error = result.err().expect(name);
        assert_eq!(error.exit_code(), 2, "{name}");
        assert!(error.to_string().contains(name), "{name}: {error}");
    }
}

#[test]
fn a_bad_value_in_a_file_is_reported_with_the_file() {
    let root = empty_root("bad-value");
    std::fs::write(
        root.join("appsettings.json"),
        r#"{ "sample": { "port": "x" } }"#,
    )
    .expect("write");
    let error = read_sample(root, &[], &[]).expect_err("must refuse");
    assert!(error.to_string().contains("appsettings.json"), "{error}");
}

#[test]
fn environment_variables_that_mean_the_same_key_refuse_to_start() {
    let error = builder("env-same-key")
        .env_vars([("APP__A__B", "1"), ("APP__A.B", "2")])
        .build()
        .err()
        .expect("must refuse");
    assert_eq!(error.exit_code(), 2);
    let text = error.to_string();
    assert!(
        text.contains("APP__A__B") && text.contains("APP__A.B"),
        "{text}"
    );
}

#[test]
fn an_array_index_has_only_one_spelling() {
    // 철자가 여럿이면 같은 자리를 두 번 적어도 알아채지 못한다.
    for index in ["[00]", "[-1]", "[ 0 ]"] {
        let key = format!("list{index}");
        for result in [
            builder("index-args").args([format!("--{key}=a")]).build(),
            builder("index-default").default_value(&key, "a").build(),
            builder("index-env")
                .env_vars([(format!("APP__LIST{index}"), "a")])
                .build(),
            build_with_file("index-file", &format!(r#"{{ "{key}": "a" }}"#)),
        ] {
            let error = result.err().expect(index);
            assert_eq!(error.exit_code(), 2);
            assert!(error.to_string().contains(&key), "{error}");
        }
    }
    // 키로 읽지 않는 이름은 파일에 있어도 된다.
    for json in [
        r#"{ "$schema": "x", "note [draft]": 1, "list[10]": 2 }"#,
        r#"{ "note [-1]": 1, "$a": 1, "$a.b": 2 }"#,
    ] {
        build_with_file("index-none", json).expect("nothing to refuse");
    }
}

#[test]
fn the_environment_prefix_replaces_app_in_every_name() {
    for prefix in ["TICKER", "ticker"] {
        builder("prefix")
            .env_prefix(prefix)
            .env_vars([
                ("TICKER_ENVIRONMENT", "Staging"),
                ("TICKER__SAMPLE__NAME", "ours"),
                ("APP_ENVIRONMENT", "Development"),
                ("APP__SAMPLE__NAME", "theirs"),
            ])
            .configure_services(|cx, services| {
                assert_eq!(cx.environment().name(), "Staging");
                assert_eq!(cx.get_string("sample.name").as_deref(), Some("ours"));
                assert!(services.is_empty());
                services.add(background("worker", |_| async { Ok(()) }));
                assert_eq!(services.len(), 1);
                Ok(())
            })
            .build()
            .expect("host builds");
    }
}

type StartFn = Box<dyn FnMut(&StartContext) -> BoxFuture<'static, Result<(), BoxError>> + Send>;

/// `start`를 시험마다 정하는 서비스. 시작에 들어갈 때와 멈출 때를 적는다.
struct Custom {
    name: &'static str,
    log: Log,
    start: StartFn,
}

impl Custom {
    fn new(
        name: &'static str,
        log: &Log,
        start: impl FnMut(&StartContext) -> BoxFuture<'static, Result<(), BoxError>> + Send + 'static,
    ) -> Self {
        Self {
            name,
            log: log.clone(),
            start: Box::new(start),
        }
    }

    /// 시작이 끝나지 않는다(긴 마이그레이션, 원격 준비).
    fn slow(name: &'static str, log: &Log) -> Self {
        Self::new(name, log, |_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(())
            })
        })
    }
}

impl HostedService for Custom {
    fn name(&self) -> &str {
        self.name
    }

    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        self.log.push(format!("start {}", self.name));
        (self.start)(cx)
    }

    fn stop<'a>(&'a mut self, _cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        self.log.push(format!("stop {}", self.name));
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_signal_is_listened_to_before_the_first_start() {
    // `shutdown_signal`은 처음 poll될 때 처리기를 단다. 곧 끝나는 `start`만 있으면 한 번도 듣지 않은 채
    // 멈춤에 들어가, 그 사이 온 신호가 정리를 자른다.
    let log = Log::default();
    let (l, listening) = (log.clone(), log.clone());
    let host = builder("listen-first")
        .configure_services(move |_, services| {
            let mut broken = Probe::new("b", &l);
            broken.fail_start = true;
            services.add(Probe::new("a", &l)).add(broken);
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async move {
        listening.push("listening");
        std::future::pending().await
    })
    .await
    .expect_err("start fails");

    assert_eq!(
        log.lines(),
        ["listening", "start a", "start b failed", "stop a"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_signal_during_a_slow_start_stops_without_waiting_for_it() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("signal-in-start")
        .configure_services(move |_, services| {
            services
                .add(Probe::new("a", &l))
                .add(Custom::slow("slow", &l))
                .add(Probe::new("c", &l));
            Ok(())
        })
        .build()
        .unwrap();

    let result = tokio::time::timeout(
        Duration::from_secs(10),
        host.run_until(tokio::time::sleep(Duration::from_secs(1))),
    )
    .await
    .expect("the signal is heard while a service is still starting");

    assert!(result.is_ok(), "{result:?}");
    // 시작을 마치지 못한 서비스도 멈춘다(시작 중 잡은 것을 놓게). 뒤의 서비스는 시작하지 않는다.
    assert_eq!(
        log.lines(),
        ["start a", "start slow", "stop slow", "stop a"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_fatal_failure_during_a_later_start_stops_the_host() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("fail-in-start")
        .configure_services(move |_, services| {
            services
                .add(Custom::new("crash", &l, |cx| {
                    cx.spawn("pump", async { Err("db gone".into()) });
                    Box::pin(async { Ok(()) })
                }))
                .add(Custom::slow("slow", &l));
            Ok(())
        })
        .build()
        .unwrap();

    let result = tokio::time::timeout(
        Duration::from_secs(10),
        host.run_until(std::future::pending()),
    )
    .await
    .expect("the failure is heard while a service is still starting");

    assert!(
        matches!(&result, Err(HostError::ServiceFailed { service, error, .. }) if service == "crash" && error.to_string().contains("db gone")),
        "{result:?}"
    );
    assert_eq!(
        log.lines(),
        ["start crash", "start slow", "stop slow", "stop crash"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_start_chooses_the_exit_code_with_stop_with_and_the_rest_do_not_start() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("exit-code-in-start")
        .configure_services(move |_, services| {
            services
                .add(Custom::new("migrate", &l, |cx| {
                    // 영구 실패: 감시자가 다시 띄우지 않기로 약속한 코드.
                    cx.lifetime()
                        .stop_with("schema is newer than this build", 78);
                    Box::pin(async { Ok(()) })
                }))
                .add(Probe::new("web", &l));
            Ok(())
        })
        .build()
        .unwrap();
    let lifetime = host.lifetime();

    let result = tokio::time::timeout(
        Duration::from_secs(10),
        host.run_until(std::future::pending()),
    )
    .await
    .expect("stops");

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(lifetime.exit_code(), 78);
    assert_eq!(log.lines(), ["start migrate", "stop migrate"]);
}

/// 앱이 정한 원인 오류: 실행 파일이 원인 사슬에서 찾아 종료 코드를 고른다.
#[derive(Debug)]
struct SchemaTooNew;

impl std::fmt::Display for SchemaTooNew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("schema is newer than this build")
    }
}

impl std::error::Error for SchemaTooNew {}

#[tokio::test(start_paused = true)]
async fn a_failed_start_keeps_its_cause_in_the_source_chain() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("start-cause")
        .configure_services(move |_, services| {
            services.add(Custom::new("migrate", &l, |_| {
                Box::pin(async { Err(Box::new(SchemaTooNew) as BoxError) })
            }));
            Ok(())
        })
        .build()
        .unwrap();

    let error = host
        .run_until(std::future::pending())
        .await
        .expect_err("start fails");

    let cause = std::error::Error::source(&error);
    assert!(
        cause
            .and_then(|cause| cause.downcast_ref::<SchemaTooNew>())
            .is_some(),
        "the cause is kept: {error:?}"
    );
    // 원인은 source에만 있다: 사슬을 찍는 쪽(anyhow `{:#}`, 실행 파일)이 두 번 찍지 않는다.
    assert_eq!(error.to_string(), "service `migrate` failed to start");
}

#[tokio::test(start_paused = true)]
async fn a_worker_failing_while_the_host_stops_is_not_reported_as_a_clean_exit() {
    // 멈춤 신호를 받고 마지막으로 비우다 실패한다. 정책이 `StopHost`면 정상 종료로 보이면 안 된다.
    let host = builder("fail-while-stopping")
        .configure_services(|_, services| {
            services.add(background("pump", |stopping| async move {
                stopping.cancelled().await;
                Err::<(), BoxError>("last flush failed".into())
            }));
            Ok(())
        })
        .build()
        .unwrap();

    let result = host.run_until(async {}).await;

    assert!(
        matches!(&result, Err(HostError::ServiceFailed { service, .. }) if service == "pump"),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_ignored_failure_while_the_host_stops_still_ends_cleanly() {
    let host = builder("ignore-while-stopping")
        .configure_services(|_, services| {
            services.add_with(
                background("extra", |stopping| async move {
                    stopping.cancelled().await;
                    Err::<(), BoxError>("last flush failed".into())
                }),
                OnFailure::Ignore,
            );
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.expect("ignored by policy");
}

#[tokio::test(start_paused = true)]
async fn a_failed_worker_keeps_its_cause_in_the_source_chain() {
    let host = builder("worker-cause")
        .configure_services(|_, services| {
            services.add(background("migrate", |_stopping| async {
                Err::<(), BoxError>(Box::new(SchemaTooNew))
            }));
            Ok(())
        })
        .build()
        .unwrap();

    let error = host
        .run_until(std::future::pending())
        .await
        .expect_err("the worker fails");

    assert!(
        std::error::Error::source(&error)
            .and_then(|cause| cause.downcast_ref::<SchemaTooNew>())
            .is_some(),
        "the cause is kept: {error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn registration_steps_add_up_in_order() {
    let log = Log::default();
    let (first, second) = (log.clone(), log.clone());
    let host = builder("configure-twice")
        .configure_services(move |_, services| {
            services.add(Probe::new("a", &first));
            Ok(())
        })
        .configure_services(move |_, services| {
            services.add(Probe::new("b", &second));
            Ok(())
        })
        .build()
        .unwrap();

    host.run_until(async {}).await.unwrap();

    assert_eq!(log.lines(), ["start a", "start b", "stop b", "stop a"]);
}

#[test]
fn a_failed_registration_keeps_its_cause_in_the_source_chain() {
    let error = builder("registration-cause")
        .configure_services(|_, _| Err(HostError::Services("queue is down".into())))
        .build()
        .err()
        .expect("registration fails");

    let cause = std::error::Error::source(&error).map(ToString::to_string);
    assert_eq!(cause.as_deref(), Some("queue is down"));
    // 원인은 source에만 있다: 사슬을 찍는 쪽이 두 번 찍지 않는다.
    assert_eq!(error.to_string(), "cannot register services");
    assert_eq!(error.exit_code(), 1);
}

#[test]
fn the_last_environment_on_the_command_line_wins_like_any_other_key() {
    let seen = Arc::new(Mutex::new(String::new()));
    let out = Arc::clone(&seen);
    builder("environment-last")
        .args(["--environment=Production", "--environment=Staging"])
        .configure_services(move |cx, _| {
            *out.lock().expect("lock") = cx.environment().name().to_owned();
            Ok(())
        })
        .build()
        .unwrap();

    assert_eq!(*seen.lock().expect("lock"), "Staging");
}

#[test]
fn a_switch_without_a_value_does_not_swallow_the_next_switch() {
    let result = builder("missing-value")
        .args(["--environment", "--logging.level=debug"])
        .build();

    assert!(
        matches!(&result, Err(HostError::Config(why)) if why.contains("--environment")),
        "{:?}",
        result.err()
    );
}

#[tokio::test(start_paused = true)]
async fn a_failure_right_after_stop_with_does_not_replace_the_code_the_app_chose() {
    // 멈춤 요청과 실패가 함께 기다리고 있을 때 어느 것을 먼저 보느냐로 결과가 갈리면 안 된다.
    for _ in 0..32 {
        let host = builder("stop-with-then-fail")
            .configure_services(|_, services| {
                services.add(Custom::new("worker", &Log::default(), |cx| {
                    let lifetime = cx.lifetime();
                    cx.spawn("work", async move {
                        lifetime.stop_with("schema is newer than this build", 78);
                        Err("cannot go on".into())
                    });
                    Box::pin(async { Ok(()) })
                }));
                Ok(())
            })
            .build()
            .unwrap();
        let lifetime = host.lifetime();

        let result = host.run_until(std::future::pending()).await;

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(lifetime.exit_code(), 78);
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_failing_after_stop_with_does_not_replace_the_code_the_app_chose() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("stop-with-then-start-fails")
        .configure_services(move |_, services| {
            services.add(Custom::new("migrate", &l, |cx| {
                let lifetime = cx.lifetime();
                cx.spawn("check", async move {
                    lifetime.stop_with("schema is newer than this build", 78);
                    Ok(())
                });
                Box::pin(async { Ok(()) })
            }));
            // 시작이 끝나는 때에는 이미 멈추기로 했다.
            services.add(Custom::new("web", &l, |cx| {
                let stop = cx.lifetime();
                Box::pin(async move {
                    while stop.exit_code() == 0 {
                        tokio::task::yield_now().await;
                    }
                    Err("port in use".into())
                })
            }));
            Ok(())
        })
        .build()
        .unwrap();
    let lifetime = host.lifetime();

    let result = host.run_until(std::future::pending()).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(lifetime.exit_code(), 78);
    assert!(log.lines().contains(&"stop migrate".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_lets_go_of_the_services_that_will_not_run_before_stopping() {
    // 앞의 워커는 보내는 쪽이 모두 사라질 때까지 비운다. 시작하지 못했거나 시작하지 않을 서비스가
    // 보내는 쪽을 쥔 채 남아 있으면 워커가 유예를 다 쓰고 버려진다.
    let log = Log::default();
    let l = log.clone();
    let host = builder("failed-start-lets-go")
        .configure_services(move |_, services| {
            let (jobs, mut queue) = tokio::sync::mpsc::channel::<()>(1);
            let worker = l.clone();
            services.add(background("drain", move |_| async move {
                while queue.recv().await.is_some() {}
                worker.push("drained");
                Ok(())
            }));
            let (held_by_broken, held_by_next) = (jobs.clone(), jobs);
            services.add(Custom::new("broken", &l, move |_| {
                let _held = &held_by_broken;
                Box::pin(async { Err("port in use".into()) })
            }));
            services.add(Custom::new("never-started", &l, move |_| {
                let _held = &held_by_next;
                Box::pin(async { Ok(()) })
            }));
            Ok(())
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();

    host.run_until(std::future::pending())
        .await
        .expect_err("start fails");

    assert!(
        log.lines().contains(&"drained".to_owned()),
        "{:?}",
        log.lines()
    );
    assert_eq!(started.elapsed().as_secs(), 0, "did not use up the grace");
}

#[tokio::test(start_paused = true)]
async fn a_panic_before_the_background_future_is_made_counts_as_a_failure() {
    let log = Log::default();
    let l = log.clone();
    let host = builder("panic-in-closure")
        .configure_services(move |_, services| {
            services.add(Probe::new("web", &l));
            services.add(background("boom", |_stopping| {
                assert!(std::env::args().count() > 1000, "no config");
                async { Ok(()) }
            }));
            Ok(())
        })
        .build()
        .unwrap();

    let result = host.run_until(std::future::pending()).await;

    assert!(
        matches!(&result, Err(HostError::ServiceFailed { error, .. }) if error.to_string().contains("panicked: no config")),
        "{result:?}"
    );
    assert_eq!(log.lines(), ["start web", "stop web"]);
}

#[tokio::test(start_paused = true)]
async fn a_late_failure_turns_code_zero_into_an_error_but_keeps_a_code_the_app_chose() {
    // 앱이 감시자와 약속한 코드(다시 띄워 줘, 띄우지 마)는 멈추다 난 실패가 바꾸지 않는다.
    for (code, fails) in [(0, true), (76, false)] {
        let host = builder("late-failure-code")
            .configure_services(|_, services| {
                services.add(background("pump", |stopping| async move {
                    stopping.cancelled().await;
                    Err::<(), BoxError>("last flush failed".into())
                }));
                Ok(())
            })
            .build()
            .unwrap();
        let lifetime = host.lifetime();

        let (result, ()) = tokio::join!(host.run_until(std::future::pending()), async {
            // 서비스가 시작한 뒤에 멈춘다(먼저 멈추면 시작하지 않는다).
            tokio::time::sleep(Duration::from_millis(1)).await;
            lifetime.stop_with("app is done", code);
        });

        assert_eq!(result.is_err(), fails, "code {code}: {result:?}");
        assert_eq!(lifetime.exit_code(), code);
    }
}
