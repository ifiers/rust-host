//! 수명: 시작 → 기다림 → 멈춤.

use std::future::{Future, poll_fn};
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::builder::{Environment, HostBuilder, LogGuard};
use crate::service::{
    Contained, Entry, Failure, OnFailure, Running, RunningTask, Services, StartContext,
    StopContext, contain,
};
use crate::{BoxError, HostError};

/// 앱을 멈추게 할 손잡이(.NET `IHostApplicationLifetime.StopApplication`과 `Environment.ExitCode`).
///
/// 멈춤 요청은 첫 것이 이긴다. 실행 파일은 `run`이 `Ok`로 돌아오면 [`Lifetime::exit_code`]로 끝낸다.
#[derive(Clone, Debug, Default)]
pub struct Lifetime {
    stop: CancellationToken,
    request: Arc<OnceLock<StopRequest>>,
}

#[derive(Debug)]
struct StopRequest {
    reason: String,
    exit_code: u8,
}

impl Lifetime {
    /// 종료 신호를 받은 것처럼 멈춘다(종료 코드 0).
    pub fn stop_application(&self) {
        self.stop_with("stop requested", 0);
    }

    /// 까닭과 종료 코드를 정해 멈춘다. 예: 다시 띄우기를 바라면 감시자와 약속한 코드.
    ///
    /// 이미 멈추기로 했으면(먼저 온 요청, 종료 신호, 시작 실패, 서비스 실패) 까닭·코드는 바뀌지 않는다.
    /// 띄운 일의 실패는 호스트가 알아본 때부터 친다. 거의 함께 부르면 이 요청이 이길 수 있고, 0이 아닌
    /// 코드를 정했으면 그 실패는 기록만 한다.
    /// 실행 파일이 1(실패)과 2(설정·옵션 오류)를 쓰므로 앱의 코드는 그와 겹치지 않게 고른다(예: 64 이상).
    pub fn stop_with(&self, reason: impl Into<String>, exit_code: u8) {
        self.settle(reason, exit_code);
        self.stop.cancel();
    }

    /// 멈춤의 까닭을 처음 한 번만 적는다. 이번에 적었으면 `true`.
    fn settle(&self, reason: impl Into<String>, exit_code: u8) -> bool {
        let request = StopRequest {
            reason: reason.into(),
            exit_code,
        };
        self.request.set(request).is_ok()
    }

    /// 앱이 정한 종료 코드. 앱이 요청하지 않고 멈췄으면(종료 신호) 0.
    ///
    /// `run`이 `Ok`일 때만 쓴다. `Err`면 [`HostError::exit_code`]로 끝낸다(멈추기 시작한 뒤에 난 실패는
    /// 이 값을 바꾸지 않는다).
    pub fn exit_code(&self) -> u8 {
        self.request.get().map_or(0, |request| request.exit_code)
    }
}

/// 만들어진 호스트. [`Host::run`]으로 돌린다.
pub struct Host {
    name: String,
    environment: Environment,
    entries: Vec<Entry>,
    shutdown_timeout: Duration,
    lifetime: Lifetime,
    /// 로그 writer의 guard. 마지막 기록 뒤에 버린다.
    log_guard: Option<LogGuard>,
}

impl Host {
    /// 빌더. `name`은 기록용 앱 이름.
    pub fn builder(name: &str) -> HostBuilder {
        HostBuilder::new(name)
    }

    pub(crate) fn new(
        name: String,
        environment: Environment,
        services: Services,
        shutdown_timeout: Duration,
        log_guard: Option<LogGuard>,
    ) -> Self {
        Self {
            name,
            environment,
            entries: services.entries,
            shutdown_timeout,
            lifetime: Lifetime::default(),
            log_guard,
        }
    }

    /// 앱을 멈추게 할 손잡이.
    pub fn lifetime(&self) -> Lifetime {
        self.lifetime.clone()
    }

    /// 멈춤 유예.
    pub fn shutdown_timeout(&self) -> Duration {
        self.shutdown_timeout
    }

    /// 종료 신호([`crate::shutdown_signal`])까지 돈다. 나머지는 [`Host::run_until`]과 같다.
    ///
    /// # Panics
    ///
    /// tokio 런타임에 시간과 입출력 드라이버가 켜져 있지 않으면 panic한다. 런타임을 직접 만들면
    /// `enable_all()`을 부른다(`#[tokio::main]`은 켠다).
    pub async fn run(self) -> Result<(), HostError> {
        self.run_until(crate::shutdown_signal()).await
    }

    /// `shutdown`이 끝날 때까지 돈다(시험·내장용).
    ///
    /// 1. 등록 순서대로 `start`. 하나라도 실패하면(`Err`, panic) 시작한 것을 역순으로 멈추고 `Err`
    ///    (실패한 서비스의 `stop`은 부르지 않는다).
    ///    시작하는 동안에도 2의 셋을 듣는다. 먼저 오면 시작 중이던 서비스의 `start`를 버리고 3으로
    ///    간다. 그 서비스도 `stop`을 부른다(시작 중 잡은 것을 놓게). 다만 기다림 없이 바로 끝나는
    ///    `start`([`crate::background`] 등)는 끊지 않는다. 그런 서비스만 이어지면 신호나 실패가 이미
    ///    왔어도 차례로 시작하고 나서 멈춘다. [`Lifetime`]의 멈춤 요청은 서비스 사이마다 본다.
    ///    시작 중 종료 코드를 정하는 약속: `start`에서 `cx.lifetime().stop_with(까닭, 코드)`를 부르고
    ///    `Ok`를 돌려준다. 뒤 서비스는 시작하지 않고, `run`은 `Ok`, [`Lifetime::exit_code`]는 그 코드다.
    ///    코드를 정하지 않고 `Err`를 돌려주면 `HostError::Start`가 원인을 `source`로 실어 실행 파일이 원인
    ///    사슬로 고를 수도 있다. 누구든 0이 아닌 코드를 먼저 정했으면 그 뒤의 시작 실패는 기록만 한다.
    /// 2. `application started`를 남기고 `shutdown`, `StopHost` 서비스의 실패,
    ///    [`Lifetime::stop_application`] 가운데 먼저 온 것을 기다린다.
    /// 3. 역순으로 한 서비스씩 멈춤 토큰을 취소하고 `stop`을 기다린 뒤, 띄운 일을 기다린다. 이 전체에
    ///    유예가 있고, 넘으면 남은 서비스를 한꺼번에 멈추며 1초 더 기다린 뒤, 못 멈춘 서비스와 일을
    ///    `warn`으로 남기고 돌아온다.
    ///    그 사이 `StopHost` 서비스가 띄운 일이 실패하면(마지막 비우기 등) 신호로 멈췄어도 `Err`다.
    ///    앱이 [`Lifetime::stop_with`]로 0이 아닌 코드를 정했으면 기록만 하고 그 코드를 둔다.
    ///
    /// 돌려준 미래값을 끝나기 전에 버리면(`timeout`, `select!`) 모든 서비스의 멈춤 토큰만 취소한다.
    /// `stop`은 부르지 않고 띄운 일도 기다리지 않는다. `shutdown`이 panic해도 이와 같고, 그 panic은
    /// 부른 쪽으로 나간다.
    ///
    /// # Panics
    ///
    /// tokio 런타임에 시간 드라이버가 켜져 있지 않으면 멈출 때 panic한다(`enable_all()`이나
    /// `enable_time()`으로 켠다).
    pub async fn run_until(
        mut self,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), HostError> {
        let root = CancellationToken::new();
        let _stop_workers_if_dropped = root.clone().drop_guard();
        let tracker = TaskTracker::new();
        let running = Running::default();
        // 상한 없는 채널의 예외: 띄운 일 하나가 많아야 한 번 보내므로 쌓이는 수가 띄운 일 수에 묶인다.
        // 상한을 두면 실패 알림을 버리거나 일이 끝나지 못하고 막힌다.
        let (failures_tx, mut failures) = mpsc::unbounded_channel::<Failure>();

        let mut shutdown = std::pin::pin!(shutdown);
        // `shutdown_signal`은 처음 poll될 때 신호 처리기를 단다. 첫 `start`보다 먼저 달아, 곧 끝나거나
        // 막는 `start`만 있어도 멈춤까지 신호를 놓치지 않는다.
        let signalled = poll_fn(|cx| Poll::Ready(shutdown.as_mut().poll(cx).is_ready())).await;
        // 이미 끝난 미래값은 다시 poll하지 않는다.
        let mut shutdown = std::pin::pin!(async move {
            if !signalled {
                shutdown.await;
            }
        });
        let stop = self.lifetime.stop.clone();
        let entries = std::mem::take(&mut self.entries);
        let mut started: Vec<Started> = Vec::with_capacity(entries.len());
        let mut ended_early = None;
        for entry in entries {
            let name = entry.name.clone();
            let stopping = root.child_token();
            let cx = StartContext {
                service: name.clone(),
                stopping: stopping.clone(),
                tracker: tracker.clone(),
                running: running.clone(),
                failures: failures_tx.clone(),
                on_failure: entry.on_failure,
                lifetime: self.lifetime.clone(),
            };
            let mut entry = entry;
            // 시작이 오래 걸려도(마이그레이션, 원격 준비) 종료 신호·멈춤 요청·치명 실패를 듣는다.
            // 앞 서비스가 `stop_with`로 멈추기로 했으면 뒤는 시작하지 않는다.
            if stop.is_cancelled() {
                ended_early = Some(Ending::Stop);
                break;
            }
            log!(debug, service = %name, "starting");
            // 곧 끝나는 시작은 끝까지 하고, 걸리는 동안 온 신호는 기다리지 않는다.
            let started_or_ended = tokio::select! {
                biased;
                result = contain(&name, || entry.service.start(&cx)) => Ok(result),
                ending = wait_ending(shutdown.as_mut(), &stop, &mut failures) => Err(ending),
            };
            match started_or_ended {
                Ok(Ok(())) => started.push(Started { entry, stopping }),
                Ok(Err(error)) => {
                    log!(error, service = %name, error = %crate::chain(error.as_ref()), "service failed to start");
                    // `stop`을 부르지 않으므로, 시작하다 띄운 일에는 여기서 멈추라고 알린다.
                    stopping.cancel();
                    // 이 서비스와 시작하지 않을 서비스는 여기서 버려진다. 멈출 때까지 쥐고 있으면, 그들이
                    // 쥔 것(채널의 보내는 쪽 등)이 사라지기를 기다리는 앞의 워커가 끝나지 못한다.
                    ended_early = Some(Ending::NotStarted {
                        service: name,
                        error,
                    });
                    break;
                }
                Err(ending) => {
                    log!(warn, service = %name, "stopping before this service finished starting");
                    // 시작 중에 잡은 것(연 자원, 띄운 일)을 놓게 이 서비스도 멈춘다.
                    started.push(Started { entry, stopping });
                    ended_early = Some(ending);
                    break;
                }
            }
        }
        drop(failures_tx);
        // 마지막 서비스가 `start`에서 멈추기로 했어도 "started"를 남기지 않는다.
        if ended_early.is_none() && stop.is_cancelled() {
            ended_early = Some(Ending::Stop);
        }
        let ending = match ended_early {
            Some(ending) => ending,
            None => {
                log!(
                    info,
                    app = %self.name,
                    environment = self.environment.name(),
                    services = started.len(),
                    "application started"
                );
                wait_ending(shutdown.as_mut(), &stop, &mut failures).await
            }
        };
        // 앱이 0이 아닌 코드를 정한 뒤에 난 실패는 그 코드를 바꾸지 않는다(멈추는 동안 난 실패와 같다).
        // 둘이 거의 함께 오면 실패를 먼저 볼 수도 있어, 까닭을 먼저 적은 쪽으로 가린다. 실패가 이기면
        // `run`이 `Err`라 실행 파일은 이 코드 1을 쓰지 않는다. 뒤늦은 요청을 막으려고 적는다.
        let ending = match ending {
            Ending::Failed(_) | Ending::NotStarted { .. }
                if !self.lifetime.settle("service failed", 1) && self.lifetime.exit_code() != 0 =>
            {
                Ending::Stop
            }
            // 신호와 멈춤 요청이 함께 와도 같다. 기록하는 까닭이 종료 코드를 정한 쪽이게 한다.
            Ending::Shutdown if !self.lifetime.settle("shutdown signal", 0) => Ending::Stop,
            ending => ending,
        };
        match &ending {
            Ending::Shutdown => log!(info, "shutdown signal received"),
            Ending::Stop => {
                let (reason, exit_code) = self
                    .lifetime
                    .request
                    .get()
                    .map_or(("stop requested", 0), |r| (r.reason.as_str(), r.exit_code));
                log!(info, reason, exit_code, "stop requested");
            }
            // 난 때에 기록했다.
            Ending::Failed(_) | Ending::NotStarted { .. } => {}
        }

        log!(info, "application stopping");
        let stop = stop_all(started, &root, &tracker, &running, self.shutdown_timeout);
        // 멈추는 동안(마지막 비우기 등) 실패한 일도 정책대로 다룬다. 먼저 온 실패가 이긴다.
        // 앱이 `stop_with`로 0이 아닌 코드를 정했으면 그 코드가 남는다(실패는 기록만).
        let failed_late = failures_while(stop, &mut failures).await;
        let failed_late = failed_late.filter(|_| self.lifetime.exit_code() == 0);
        log!(info, "application stopped");
        // 마지막 기록까지 내보낸 뒤 guard를 버린다(막히지 않는 writer가 남은 줄을 쓴다).
        drop(self.log_guard.take());

        // 서비스의 오류는 돌려줄 때 꺼낸다. 미리 꺼내면, 멈추는 중에 이 미래값이 버려질 때 오류의
        // `Drop`에서 난 panic이 밖으로 나간다.
        match ending {
            Ending::Failed(failure) => Err(failure.into()),
            Ending::NotStarted { service, error } => Err(HostError::Start {
                service,
                error: error.into_inner(),
            }),
            Ending::Shutdown | Ending::Stop => failed_late.map_or(Ok(()), |f| Err(f.into())),
        }
    }
}

impl From<Failure> for HostError {
    fn from(failure: Failure) -> Self {
        Self::ServiceFailed {
            service: failure.service,
            task: failure.task,
            error: failure.error.into_inner(),
        }
    }
}

/// 유예가 다 된 뒤(`deadline` 취소) 서비스가 서둘러 끝낼 시간. 이것도 넘으면 기다리지 않는다.
pub(crate) const HURRY: Duration = Duration::from_secs(1);

/// 시작에 들어간 서비스와 그 멈춤 토큰(`root`의 자식).
struct Started {
    entry: Entry,
    stopping: CancellationToken,
}

/// 역순으로 한 서비스씩 멈춤 토큰을 취소하고 `stop`을 부른 뒤, 띄운 일을 기다린다. 앞 서비스는 뒤
/// 서비스의 `stop`이 끝날 때까지 멈추라는 말을 듣지 않는다. 전체에 유예가 있다.
///
/// 유예가 다 되면 더는 순서를 지키지 않는다. 멈춤 토큰과 `deadline`을 모두 취소하고, 차례가 오지 않은
/// 서비스의 `stop`도 한꺼번에 불러 [`HURRY`]만큼 더 기다린다. 그래도 못 멈춘 서비스와 안 끝난
/// 일(`서비스/일`)은 `warn`으로 남기고 돌아온다(남은 비동기 일은 런타임이 끝날 때 버려진다.
/// `spawn_blocking`으로 띄운 일은 런타임이 끝나기를 기다린다).
async fn stop_all(
    started: Vec<Started>,
    root: &CancellationToken,
    tracker: &TaskTracker,
    running: &Running,
    grace: Duration,
) {
    let deadline = CancellationToken::new();
    let unstopped = Running::default();
    let mut waiting: Vec<_> = started
        .into_iter()
        .map(|started| {
            let name = started.entry.name.clone();
            stop_one(started, deadline.child_token(), unstopped.enter(name))
        })
        .map(Box::pin)
        .collect();
    tracker.close();

    let in_order = async {
        while let Some(last) = waiting.last_mut() {
            last.await;
            waiting.pop();
        }
        tracker.wait().await;
    };
    if tokio::time::timeout(grace, in_order).await.is_ok() {
        return;
    }
    root.cancel();
    deadline.cancel();
    log!(
        warn,
        grace_secs = grace.as_secs(),
        services = ?unstopped.names(),
        tasks = ?running.names(),
        "shutdown grace elapsed; asking services to hurry"
    );
    waiting.reverse(); // 부르는 차례는 그대로 뒤 서비스부터다.
    let all_at_once = async {
        poll_fn(|cx| {
            waiting.retain_mut(|stop| stop.as_mut().poll(cx).is_pending());
            if waiting.is_empty() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        tracker.wait().await;
    };
    if tokio::time::timeout(HURRY, all_at_once).await.is_err() {
        log!(
            warn,
            services = ?unstopped.names(),
            tasks = ?running.names(),
            "services still running; stopping anyway"
        );
    }
}

/// 서비스 하나를 멈춘다. 처음 poll될 때 멈춤 토큰을 취소하므로, 차례가 올 때까지 poll하지 않는다.
///
/// 자기 멈춤 마감(`ServiceOptions::stop_timeout`)이 있으면 그때 이 서비스의 `deadline`만 취소하고
/// [`HURRY`]만큼 더 기다린 뒤, 그래도 안 끝나면 `warn`을 남기고 돌아온다.
async fn stop_one(started: Started, deadline: CancellationToken, _unstopped: RunningTask) {
    let Started {
        mut entry,
        stopping,
    } = started;
    let name = entry.name.clone();
    stopping.cancel();
    let cx = StopContext {
        deadline: deadline.clone(),
    };
    let stop_timeout = entry.stop_timeout;
    let mut stop = Box::pin(contain(&name, || entry.service.stop(&cx)));
    let stopped = match stop_timeout {
        None => Some(stop.await),
        Some(limit) => match tokio::time::timeout(limit, &mut stop).await {
            Ok(result) => Some(result),
            Err(_) => {
                deadline.cancel();
                log!(
                    warn,
                    service = %name,
                    stop_timeout_ms = limit.as_millis(),
                    "service stop deadline elapsed; asking it to hurry"
                );
                tokio::time::timeout(HURRY, stop).await.ok()
            }
        },
    };
    match stopped {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            log!(warn, service = %name, error = %crate::chain(error.as_ref()), "service did not stop cleanly");
        }
        None => log!(warn, service = %name, "service still stopping; moving on"),
    }
}

/// 기다림을 끝내는 것.
enum Ending {
    Shutdown,
    Stop,
    Failed(Failure),
    /// 시작하지 못한 서비스가 있다.
    NotStarted {
        service: String,
        error: Contained<BoxError>,
    },
}

/// 종료 신호, 멈춤 요청, `StopHost` 실패 가운데 먼저 온 것. 셋 다 취소해도 안전하다.
async fn wait_ending(
    shutdown: std::pin::Pin<&mut (impl Future<Output = ()> + Send)>,
    stop: &CancellationToken,
    failures: &mut mpsc::UnboundedReceiver<Failure>,
) -> Ending {
    tokio::select! {
        () = shutdown => Ending::Shutdown,
        () = stop.cancelled() => Ending::Stop,
        failure = first_fatal(failures) => Ending::Failed(failure),
    }
}

/// `StopHost` 정책의 첫 실패. `Ignore` 정책은 기록하고 계속 기다린다. 채널이 닫히면 영영 기다린다.
async fn first_fatal(failures: &mut mpsc::UnboundedReceiver<Failure>) -> Failure {
    while let Some(failure) = failures.recv().await {
        match failure.on_failure {
            OnFailure::StopHost => {
                log!(
                    error,
                    service = %failure.service,
                    task = %failure.task,
                    error = %crate::chain(failure.error.as_ref()),
                    "service failed; stopping the host"
                );
                return failure;
            }
            OnFailure::Ignore => {
                log!(
                    error,
                    service = %failure.service,
                    task = %failure.task,
                    error = %crate::chain(failure.error.as_ref()),
                    "service failed; ignored by policy"
                );
            }
        }
    }
    std::future::pending().await
}

/// `stop`이 끝날 때까지 나는 실패를 바로 기록하고, `StopHost` 정책의 첫 실패를 돌려준다.
async fn failures_while(
    stop: impl Future<Output = ()>,
    failures: &mut mpsc::UnboundedReceiver<Failure>,
) -> Option<Failure> {
    let mut first = None;
    let mut note = |failure: Failure| {
        log!(
            error,
            service = %failure.service,
            task = %failure.task,
            error = %crate::chain(failure.error.as_ref()),
            "service failed while the host was stopping"
        );
        if failure.on_failure == OnFailure::StopHost {
            first.get_or_insert(failure);
        }
    };
    let mut stop = std::pin::pin!(stop);
    loop {
        tokio::select! {
            Some(failure) = failures.recv() => note(failure),
            () = &mut stop => break,
        }
    }
    while let Ok(failure) = failures.try_recv() {
        note(failure);
    }
    first
}
