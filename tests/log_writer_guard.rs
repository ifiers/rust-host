//! 막히지 않는 writer(예: `tracing_appender::non_blocking`)의 guard를 호스트가 쥔다.
//! guard는 앱이 멈춘 뒤 마지막 기록("application stopped")까지 남긴 다음에 버려진다.
//!
//! 전역 구독자는 프로세스에 한 번만 켜지므로 따로 된 시험 바이너리에 둔다.

mod common;

use std::sync::{Arc, Mutex};

use common::{Captured, empty_root};
use host::Host;

/// `WorkerGuard` 흉내: 버려질 때 그때까지의 기록을 적어 둔다(진짜는 이때 남은 줄을 내보낸다).
struct Guard {
    log: Captured,
    seen_at_drop: Arc<Mutex<Option<String>>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let text = self.log.text();
        *self.seen_at_drop.lock().expect("lock") = Some(text);
    }
}

#[tokio::test]
async fn the_host_holds_the_writer_guard_until_after_the_last_log_line() {
    let log = Captured::default();
    let seen_at_drop = Arc::new(Mutex::new(None));

    let host = Host::builder("log-writer-guard")
        .content_root(empty_root("log-writer-guard"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer_with_guard({
            let log = log.clone();
            let seen_at_drop = Arc::clone(&seen_at_drop);
            move |_cx| {
                let guard = Guard {
                    log: log.clone(),
                    seen_at_drop,
                };
                Ok((move || log.clone(), guard))
            }
        })
        .build()
        .expect("host builds");
    assert!(
        seen_at_drop.lock().expect("lock").is_none(),
        "the guard lives while the host does"
    );

    host.run_until(async {}).await.expect("runs");

    let seen = seen_at_drop.lock().expect("lock").clone();
    let seen = seen.expect("the guard is dropped when the host is done");
    assert!(seen.contains("application stopped"), "got: {seen:?}");
}
