//! 호스티드 서비스(.NET `IHostedService`·`BackgroundService`).

use std::future::{Future, poll_fn};
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::lifetime::Lifetime;
use crate::{BoxError, BoxFuture};

/// 호스트가 시작하고 멈추는 것. 백그라운드 워커, 한 번 돌고 끝나는 배치, 앱이 더하는 수신기(전송
/// 어댑터)가 모두 이것이다.
///
/// - `start`는 준비될 때까지 기다렸다 돌아온다(읽기 모델 만들기, 연결 열기). 오래 도는 일은
///   [`StartContext::spawn`]으로 띄운다. `Err`면 호스트가 시작을 멈추고 이미 시작한 것을 역순으로 멈춘다.
/// - `stop`은 새 일을 받지 않고 진행 중인 일을 마친다. 역순으로 한 서비스씩 부르므로 걸린 시간이
///   더해진다. 오래 걸릴 수 있으면 [`ServiceOptions::stop_timeout`]으로 전체 유예를 다 쓰지 않게 한다.
///   [`StopContext::deadline`]이 취소되면(전체 유예나 이 서비스의 멈춤 마감이 다 됨) 서두른다.
///   시작 중에 종료 신호가 오면 `start`가 끝나지 않은 채 `stop`이 불린다: 시작 중 무엇을 잡았든(또는
///   아무것도 안 잡았어도) 견디게 짠다.
/// - `start`가 `Err`를 돌려주면 이 서비스의 `stop`은 불리지 않는다. 그때까지 잡은 것은 `Err`를 돌려주기
///   전에 스스로 놓거나 `Drop`에 맡긴다. [`StartContext::spawn`]으로 띄운 일의 멈춤 토큰은 취소된다.
/// - `start`의 panic은 `start`의 `Err`와, `stop`의 panic은 `stop`의 `Err`와 같다. 원인 오류의 글은
///   `panicked: ..`다. 서비스, 버려진 `start`·`stop`, 돌려준 오류의 `Drop`에서 난 panic은 기록만 한다. 그래서 하나가
///   panic해도 나머지 서비스는 순서대로 멈춘다. `panic = "abort"`로 빌드한 앱에서는 잡을 수 없어
///   프로세스가 바로 끝난다.
/// - `start`, `stop`, 띄운 일은 `.await` 없이 스레드를 오래 막지 않는다. 막는 동안에는 호스트가 종료 신호도
///   유예도 보지 못한다. 막는 일은 `tokio::task::spawn_blocking`으로 띄우고 기다린다.
pub trait HostedService: Send + 'static {
    /// 기록에 쓰는 이름. 등록할 때 한 번 읽는다.
    fn name(&self) -> &str;

    /// 시작한다.
    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>>;

    /// 멈춘다. `Err`는 `warn`으로 남기기만 하고 `run`의 결과와 종료 코드를 바꾸지 않는다.
    fn stop<'a>(&'a mut self, cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>>;
}

/// 서비스가 띄운 일이 실패(`Err`·panic)했을 때 호스트가 할 일(.NET
/// `BackgroundServiceExceptionBehavior`). 서비스마다 정한다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum OnFailure {
    /// 호스트를 멈춘다(기본). `run`은 `Err`를 돌려준다.
    #[default]
    StopHost,
    /// 기록만 하고 계속 돈다.
    Ignore,
}

/// 서비스 하나의 등록 선택. `OnFailure`에서 바로 만들 수도 있다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServiceOptions {
    /// 띄운 일이 실패했을 때.
    pub on_failure: OnFailure,
    /// 이 서비스의 멈춤 마감. 넘으면 이 서비스의 `deadline`을 취소하고 조금(1초) 더 기다린 뒤
    /// 기록하고 다음 서비스로 간다. 없으면 전체 유예(`host.shutdown_timeout_secs`)만 걸린다.
    ///
    /// 그 1초도 넘긴 `stop`은 기다리던 `.await`에서 버려지고 서비스도 버려진다. `stop` 안에서 하던 일은
    /// 거기서 끊긴다.
    ///
    /// 묶는 것은 `stop` 호출뿐이다. 서비스가 [`StartContext::spawn`]으로 띄운 일은 호스트가 마지막에
    /// 전체 유예 안에서 기다린다. 띄운 일도 빨리 끝나야 하면 `stop`이 그 일을 끝내고 기다린다.
    pub stop_timeout: Option<Duration>,
}

impl ServiceOptions {
    /// 실패 정책.
    #[must_use]
    pub fn on_failure(mut self, on_failure: OnFailure) -> Self {
        self.on_failure = on_failure;
        self
    }

    /// 멈춤 마감.
    #[must_use]
    pub fn stop_timeout(mut self, limit: Duration) -> Self {
        self.stop_timeout = Some(limit);
        self
    }
}

impl From<OnFailure> for ServiceOptions {
    fn from(on_failure: OnFailure) -> Self {
        Self::default().on_failure(on_failure)
    }
}

pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) service: Contained<Box<dyn HostedService>>,
    pub(crate) on_failure: OnFailure,
    pub(crate) stop_timeout: Option<Duration>,
}

/// 등록한 서비스 목록. 등록 순서가 시작 순서이고, 멈춤은 역순이다.
#[derive(Default)]
pub struct Services {
    pub(crate) entries: Vec<Entry>,
}

impl Services {
    /// 서비스를 등록한다(실패 정책 `StopHost`).
    pub fn add(&mut self, service: impl HostedService) -> &mut Self {
        self.add_with(service, OnFailure::StopHost)
    }

    /// 실패 정책·멈춤 마감을 정해 등록한다.
    pub fn add_with(
        &mut self,
        service: impl HostedService,
        options: impl Into<ServiceOptions>,
    ) -> &mut Self {
        let options = options.into();
        let name = service.name().to_owned();
        self.entries.push(Entry {
            service: Contained::new(&name, Box::new(service)),
            name,
            on_failure: options.on_failure,
            stop_timeout: options.stop_timeout,
        });
        self
    }

    /// 등록한 수.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 비었나.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

pub(crate) struct Failure {
    pub(crate) service: String,
    pub(crate) task: String,
    pub(crate) error: Contained<BoxError>,
    pub(crate) on_failure: OnFailure,
}

/// 아직 안 끝난 것의 이름: 띄운 일(`서비스/일`)이나 멈추지 못한 서비스. 유예가 지났을 때 무엇이
/// 남았는지 기록하려고 둔다.
#[derive(Clone, Default)]
pub(crate) struct Running(Arc<Mutex<Vec<String>>>);

impl Running {
    pub(crate) fn names(&self) -> Vec<String> {
        self.lock().clone()
    }

    /// 이름을 올린다. 돌려준 것을 버리면 내린다.
    pub(crate) fn enter(&self, name: String) -> RunningTask {
        self.lock().push(name.clone());
        RunningTask {
            running: self.clone(),
            name,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct RunningTask {
    running: Running,
    name: String,
}

impl Drop for RunningTask {
    fn drop(&mut self) {
        let mut names = self.running.lock();
        // 이름이 같은 일이 여럿이면 하나만 내린다.
        if let Some(at) = names.iter().position(|name| *name == self.name) {
            names.remove(at);
        }
    }
}

/// `start`가 받는 것.
pub struct StartContext {
    pub(crate) service: String,
    pub(crate) stopping: CancellationToken,
    pub(crate) tracker: TaskTracker,
    pub(crate) running: Running,
    pub(crate) failures: mpsc::UnboundedSender<Failure>,
    pub(crate) on_failure: OnFailure,
    pub(crate) lifetime: Lifetime,
}

impl StartContext {
    /// 이 서비스의 멈춤 토큰. 호스트가 멈출 때 이 서비스의 차례가 오면(`stop`을 부르기 직전에) 취소된다.
    /// 나중에 등록한 서비스의 `stop`이 모두 끝난 뒤다. 전체 유예가 다 되면 차례와 상관없이 취소된다.
    pub fn stopping(&self) -> CancellationToken {
        self.stopping.clone()
    }

    /// 앱을 멈추게 할 손잡이.
    pub fn lifetime(&self) -> Lifetime {
        self.lifetime.clone()
    }

    /// 오래 도는 일을 띄운다. `Err`를 내거나 panic하면 이 서비스의 실패 정책대로 한다(panic 글이
    /// 실패에 실린다). 호스트는 멈출 때 띄운 일이 모두 끝나기를(유예 안에서) 기다린다.
    ///
    /// 이 서비스의 `stop`이 기다리지 않은 일은, 먼저 등록한 서비스가 멈추는 동안에도 돌 수 있다. 그 일이
    /// 끝난 뒤에 앞 서비스가 멈춰야 하면 `stop`에서 손잡이를 기다린다([`background`]는 그렇게 한다).
    ///
    /// 돌려준 손잡이를 `abort`하면 그 일 자체가 멈춘다(실패로 치지 않는다).
    pub fn spawn<F>(&self, task: &str, future: F) -> JoinHandle<()>
    where
        F: Future<Output = Result<(), BoxError>> + Send + 'static,
    {
        let running = self.running.enter(format!("{}/{task}", self.service));
        let failures = self.failures.clone();
        let service = self.service.clone();
        let task = task.to_owned();
        let on_failure = self.on_failure;
        self.tracker.spawn(async move {
            let _running = running;
            // panic을 여기서 잡는다. 일을 따로 띄워 `JoinError`로 받으면 `tracker`가 abort한 일이
            // 정리되기를 기다리지 못한다.
            let Err(error) = contain(&service, || future).await else {
                return;
            };
            let _ = failures.send(Failure {
                service,
                task,
                error,
                on_failure,
            });
        })
    }
}

/// 서비스의 코드를 부르고 기다린다. 부를 때든 기다릴 때든 panic하면 `Err`다.
///
/// 끝나면 미래값을 바로 버린다(돌아오기 전에 그것이 쥔 것을 놓게). 도중에 버려지며 난 panic도 밖으로
/// 내보내지 않는다.
pub(crate) async fn contain<F>(
    service: &str,
    call: impl FnOnce() -> F,
) -> Result<(), Contained<BoxError>>
where
    F: Future<Output = Result<(), BoxError>>,
{
    let mut work = Contained::new(service, Box::pin(async move { call().await }));
    // panic한 미래값은 다시 poll하지 않는다(`AssertUnwindSafe`).
    poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(polled) => polled,
            Err(payload) => Poll::Ready(Err(panicked(payload).into())),
        },
    )
    .await
    .map_err(|error| Contained::new(service, error))
}

/// 서비스의 것(서비스 자체, 미래값, 오류). 버려질 때 난 panic을 잡아 기록한다. 두면 다른 서비스의
/// 멈춤이 끊긴다.
pub(crate) struct Contained<T> {
    service: String,
    /// 버려지거나 꺼낼 때만 비운다.
    value: Option<T>,
}

impl<T> Contained<T> {
    fn new(service: &str, value: T) -> Self {
        Self {
            service: service.to_owned(),
            value: Some(value),
        }
    }

    /// 호스트 밖으로 내보낼 때 꺼낸다.
    pub(crate) fn into_inner(mut self) -> T {
        self.value.take().expect(PRESENT)
    }
}

const PRESENT: &str = "taken only on drop or into_inner";

impl<T> Deref for Contained<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value.as_ref().expect(PRESENT)
    }
}

impl<T> DerefMut for Contained<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value.as_mut().expect(PRESENT)
    }
}

impl<T> Drop for Contained<T> {
    fn drop(&mut self) {
        let value = self.value.take();
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
            log!(
                error,
                service = %self.service,
                error = %panicked(payload),
                "service panicked while being dropped"
            );
        }
    }
}

/// panic 값을 실패의 글로(`panic!`은 `&str`이나 `String`을 싣는다).
fn panicked(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-text panic value");
    let message = format!("panicked: {message}");
    crate::quietly(|| drop(payload));
    message
}

/// `stop`이 받는 것.
pub struct StopContext {
    pub(crate) deadline: CancellationToken,
}

impl StopContext {
    /// 전체 유예나 이 서비스의 멈춤 마감([`ServiceOptions::stop_timeout`])이 다 되면 취소된다.
    /// 그 뒤에는 기다리지 말고 끝낸다. 이 서비스에만 걸린 것일 수 있으니 다른 서비스의 일을 버리는
    /// 신호로 쓰지 않는다.
    pub fn deadline(&self) -> CancellationToken {
        self.deadline.clone()
    }
}

/// 백그라운드 워커(.NET `BackgroundService`). [`background`]로 만든다.
pub struct Background<F> {
    name: String,
    run: Option<F>,
    task: Option<JoinHandle<()>>,
}

/// 멈춤 토큰을 받는 비동기 함수 하나를 서비스로 만든다.
///
/// 토큰은 나중에 등록한 서비스가 모두 멈춘 뒤에 취소되고, 먼저 등록한 서비스는 이 함수가 끝난 뒤에
/// 멈춘다. 뒤 서비스가 멈추면서 넣은 일까지 처리하려면, 토큰이 취소된 뒤 남은 것을 비우고 끝낸다.
/// 멈춤 마감이나 전체 유예가 다 된 것은 이 함수에 알리지 않는다. 그것을 보고 서둘러야 하면
/// [`HostedService`]를 구현해 [`StopContext::deadline`]을 본다.
///
/// ```no_run
/// # async fn pump_once() -> Result<(), host::BoxError> { Ok(()) }
/// # async fn pump_rest() -> Result<(), host::BoxError> { Ok(()) }
/// # fn register(services: &mut host::Services) {
/// services.add(host::background("outbox-pump", |stopping| async move {
///     while !stopping.is_cancelled() { pump_once().await?; }
///     pump_rest().await // 뒤 서비스가 멈추면서 넣은 것까지
/// }));
/// # }
/// ```
pub fn background<F, Fut>(name: &str, run: F) -> Background<F>
where
    F: FnOnce(CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
{
    Background {
        name: name.to_owned(),
        run: Some(run),
        task: None,
    }
}

impl<F, Fut> HostedService for Background<F>
where
    F: FnOnce(CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let run = self.run.take().ok_or("background service started twice")?;
            let stopping = cx.stopping();
            // 닫힘도 띄운 일 안에서 부른다. 미래값을 만들기 전에 난 panic도 실패 정책대로 다룬다.
            self.task = Some(cx.spawn(&self.name, async move { run(stopping).await }));
            Ok(())
        })
    }

    fn stop<'a>(&'a mut self, _cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let Some(task) = self.task.take() else {
                return Ok(());
            };
            // 멈춤 토큰은 호스트가 `stop` 직전에 취소했다. 언제까지 기다릴지는 호스트가 정한다(마감 뒤
            // 1초까지). 마감을 여기서 보면 그 1초를 쓰지 못한다.
            let _ = task.await;
            Ok(())
        })
    }
}
