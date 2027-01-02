//! 종료 신호.

/// 종료 신호 가운데 하나가 오면 끝난다.
///
/// - 모든 플랫폼: Ctrl+C.
/// - Unix: SIGTERM(컨테이너·systemd의 정상 종료).
/// - Windows: Ctrl+Break, 콘솔 창 닫기, 로그오프, 시스템 종료. 창 닫기·로그오프·시스템 종료는
///   Windows가 처리기에 몇 초만 주고 프로세스를 끝내므로, 유예가 그보다 길어도 그 안에서 잘린다.
///
/// Unix의 SIGQUIT(코어 덤프)과 SIGHUP(터미널 닫힘)은 듣지 않으므로 OS 기본 동작대로 프로세스가 바로
/// 끝난다.
///
/// 끝나거나 버려진 뒤에는 듣지 않는다. 그 뒤에 온 신호는 Windows에서는 프로세스를 바로 끝내고,
/// Unix에서는 무시된다(tokio가 처리기를 되돌리지 않는다. 바로 끝내려면 SIGKILL).
///
/// 신호를 들을 수 없으면(드문 OS 오류) 기록하고 그 신호는 빼고 기다린다.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl+C");
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = ctrl_c => {}
        () = platform() => {}
    }
}

#[cfg(unix)]
async fn platform() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            term.recv().await;
        }
        Err(error) => {
            tracing::error!(%error, "cannot listen for SIGTERM");
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(windows)]
async fn platform() {
    use tokio::signal::windows;

    async fn wait<F, E>(name: &str, listen: F)
    where
        F: FnOnce() -> Result<E, std::io::Error>,
        E: Recv,
    {
        match listen() {
            Ok(mut stream) => stream.recv_one().await,
            Err(error) => {
                tracing::error!(%error, signal = name, "cannot listen for console signal");
                std::future::pending::<()>().await;
            }
        }
    }

    tokio::select! {
        () = wait("ctrl_break", windows::ctrl_break) => {}
        () = wait("ctrl_close", windows::ctrl_close) => {}
        () = wait("ctrl_logoff", windows::ctrl_logoff) => {}
        () = wait("ctrl_shutdown", windows::ctrl_shutdown) => {}
    }
}

/// tokio의 Windows 신호 흐름들은 타입이 달라 하나로 다루려고 둔 작은 트레이트.
#[cfg(windows)]
trait Recv {
    async fn recv_one(&mut self);
}

#[cfg(windows)]
macro_rules! impl_recv {
    ($($ty:ty),*) => {$(
        impl Recv for $ty {
            async fn recv_one(&mut self) {
                self.recv().await;
            }
        }
    )*};
}

#[cfg(windows)]
impl_recv!(
    tokio::signal::windows::CtrlBreak,
    tokio::signal::windows::CtrlClose,
    tokio::signal::windows::CtrlLogoff,
    tokio::signal::windows::CtrlShutdown
);

#[cfg(not(any(unix, windows)))]
async fn platform() {
    std::future::pending::<()>().await;
}
