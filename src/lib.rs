//! 앱 수명 호스트. .NET Generic Host(`Microsoft.Extensions.Hosting`)를 옮겼다(ADR 0004).
//!
//! ```no_run
//! # use host::{BoxError, Host, HostError};
//! # #[derive(Clone)]
//! # struct Queue;
//! # impl Queue { fn connect(_: &AppOptions) -> Result<Self, BoxError> { Ok(Self) } }
//! # #[derive(serde::Deserialize)]
//! # struct AppOptions {}
//! # impl host::Options for AppOptions { const SECTION: &'static str = "app"; }
//! # fn relay(_: Queue) -> impl host::HostedService { host::background("relay", |_| async { Ok(()) }) }
//! # fn worker(_: Queue, _: &AppOptions) -> impl host::HostedService + use<> {
//! #     host::background("worker", |_| async { Ok(()) })
//! # }
//! # async fn app(args: Vec<String>) -> Result<(), HostError> {
//! let host = Host::builder("app")
//!     .args(args)                                            // 명령줄. `env::args`는 유니코드가 아니면 panic
//!     .configure_services(|cx, services| {
//!         let options: AppOptions = cx.options()?;          // 묶고 검증(틀리면 시작 거부)
//!         let queue = Queue::connect(&options)              // 서비스가 쓸 것은 여기서 만들어 넘긴다
//!             .map_err(HostError::Services)?;
//!         services.add(relay(queue.clone()));                // 등록 순서 = 시작 순서
//!         services.add(worker(queue, &options));             // 앱의 일(워커, 배치, 수신기)
//!         Ok(())
//!     })
//!     .build()?;                                             // 설정 → 로깅 → 등록
//! host.run().await                                           // 신호까지 돌고, 역순으로 멈춘다
//! # }
//! ```
//!
//! - 설정 계층: 기본값 → `appsettings.json` → `appsettings.<환경>.json` → 환경 변수
//!   `APP__섹션__키` → 명령줄 `--섹션.키=값`(뒤가 이긴다). [`Options`]로 타입 있게 읽고 검증한다.
//! - 로깅: 섹션 `logging.level`(`EnvFilter` 지시문)로 `tracing` 구독자를 켠다. 출력은 표준 출력이고
//!   [`HostBuilder::log_writer`]로 바꾼다.
//! - 수명: [`HostedService`]를 등록 순서대로 시작하고, 종료 신호(Ctrl+C·SIGTERM·Windows 콘솔
//!   닫기)·서비스 실패·[`Lifetime::stop_application`]·[`Lifetime::stop_with`](까닭과 종료 코드)
//!   가운데 먼저 온 것에서 역순으로 멈춘다. 멈춤 전체에 유예(`host.shutdown_timeout_secs`)가 있고,
//!   서비스마다 멈춤 마감([`ServiceOptions`])을 더할 수 있다.
//!
//! 이 크레이트는 전송·도메인·미디에이터를 모른다.

/// 기록 한 줄. 호스트의 기록은 모두 이것으로 남긴다. 구독자와 writer는 앱이 고르므로 panic할 수 있고,
/// 그 panic이 나가면 남은 서비스의 멈춤이 끊긴다.
macro_rules! log {
    ($level:ident, $($event:tt)+) => {
        $crate::quietly(|| tracing::$level!($($event)+))
    };
}

/// README의 예제도 컴파일되는지 본다.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod builder;
mod lifetime;
mod service;
mod signal;

use std::fmt;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;

pub use builder::{Environment, HostBuilder, HostContext, Options};
pub use lifetime::{Host, Lifetime};
pub use service::{
    Background, HostedService, OnFailure, ServiceOptions, Services, StartContext, StopContext,
    background,
};
pub use signal::shutdown_signal;
pub use tokio_util::sync::CancellationToken;

/// 트레이트 객체로 쓸 수 있는 비동기 메서드의 반환 타입.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 서비스가 돌려주는 오류.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// 호스트를 만들거나 돌리다 난 실패. `Display`는 원인을 싣지 않으므로, 찍는 쪽은
/// [`std::error::Error::source`] 사슬까지 찍는다.
#[derive(Debug)]
#[non_exhaustive]
pub enum HostError {
    /// 설정을 읽지 못했다(파일 모양, 명령줄, 로깅 지시문).
    Config(String),
    /// 옵션 묶기·검증 실패. 시작을 거부한다.
    Options {
        /// 섹션 이름.
        section: &'static str,
        /// 까닭.
        reason: String,
    },
    /// 등록 단계(`configure_services`)가 실패했다. 닫힘이 원인 오류를 담아 돌려준다.
    /// 원인은 [`std::error::Error::source`]로 꺼낸다.
    Services(BoxError),
    /// 서비스가 시작하지 못했다. 이미 시작한 서비스는 역순으로 멈췄다.
    /// 원인은 [`std::error::Error::source`]로 꺼낸다(영구·일시 실패를 가를 때).
    Start {
        /// 서비스 이름.
        service: String,
        /// 서비스가 돌려준 원인 오류(panic이면 `panicked: ..`).
        error: BoxError,
    },
    /// `StopHost` 정책 서비스가 띄운 일이 실패했다(도는 중이거나, 멈추는 중 마지막 일에서).
    /// 원인은 [`std::error::Error::source`]로 꺼낸다.
    ServiceFailed {
        /// 서비스 이름.
        service: String,
        /// 띄운 일의 이름.
        task: String,
        /// 일이 돌려준 원인 오류(panic이면 `panicked: ..`).
        error: BoxError,
    },
}

impl HostError {
    /// 실행 파일의 종료 코드: 설정·옵션이 틀리면 2(시작 거부), 그 밖의 실패는 1.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config(_) | Self::Options { .. } => 2,
            Self::Services(_) | Self::Start { .. } | Self::ServiceFailed { .. } => 1,
        }
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(why) => write!(f, "bad configuration: {why}"),
            Self::Options { section, reason } => {
                write!(f, "bad options in section `{section}`: {reason}")
            }
            // 원인은 `source`로 낸다(사슬을 찍는 쪽이 두 번 찍지 않게).
            Self::Services(_) => f.write_str("cannot register services"),
            Self::Start { service, .. } => write!(f, "service `{service}` failed to start"),
            Self::ServiceFailed { service, task, .. } => {
                write!(f, "service `{service}` failed in task `{task}`")
            }
        }
    }
}

/// 오류와 그 원인 사슬을 한 줄로(`바깥: 안쪽: ..`). 기록에 원인까지 남긴다.
///
/// 글로 바꾸는 것은 서비스의 코드다. 거기서 panic하면 그때까지의 글만 남긴다.
pub(crate) fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut line = String::new();
    quietly(|| {
        line.push_str(&error.to_string());
        let mut cause = error.source();
        while let Some(inner) = cause {
            line.push_str(&format!(": {inner}"));
            cause = inner.source();
        }
    });
    line
}

/// 실패해도 호스트가 할 일은 그대로인 것을 한다. 거기서 난 panic은 버린다.
pub(crate) fn quietly(work: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(work)) {
        // panic 값은 버리다가 또 panic할 수 있다.
        std::mem::forget(payload);
    }
}

impl std::error::Error for HostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Services(error)
            | Self::Start { error, .. }
            | Self::ServiceFailed { error, .. } => Some(error.as_ref()),
            Self::Config(_) | Self::Options { .. } => None,
        }
    }
}
