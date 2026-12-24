//! 시작 단계의 기록: 마지막 서비스가 `start`에서 멈추기로 하면 "application started"를 남기지 않는다.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

use std::io::Write;
use std::sync::{Arc, Mutex};

use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 시작하면서 앱을 멈추기로 한다(예: 마이그레이션만 하고 끝내는 실행).
struct MigrateOnly;

impl HostedService for MigrateOnly {
    fn name(&self) -> &str {
        "migrate"
    }

    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        cx.lifetime().stop_with("migrate only", 64);
        Box::pin(async { Ok(()) })
    }

    fn stop<'a>(&'a mut self, _cx: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_stop_asked_by_the_last_start_does_not_claim_the_application_started() {
    let captured = Captured::default();
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("host-start-logging");
    std::fs::create_dir_all(&root).expect("test dir");
    let host = Host::builder("start-logging")
        .content_root(root)
        .env_vars(Vec::<(String, String)>::new())
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(|_, services| {
            services.add(MigrateOnly);
            Ok(())
        })
        .build()
        .expect("host builds");
    let lifetime = host.lifetime();

    let result = host.run_until(std::future::pending()).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(lifetime.exit_code(), 64);
    let text = String::from_utf8(captured.0.lock().expect("lock").clone()).expect("utf-8");
    assert!(text.contains("stop requested"), "got: {text:?}");
    assert!(!text.contains("application started"), "got: {text:?}");
}
