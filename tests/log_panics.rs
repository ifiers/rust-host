//! 기록이 panic해도 호스트는 서비스를 끝까지 멈춘다. writer와 구독자는 앱이 고르므로 panic할 수 있다.
//!
//! 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use common::empty_root;
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

/// 켜진 뒤에는 쓸 때마다 panic한다.
#[derive(Clone, Default)]
struct Breaks(Arc<AtomicBool>);

impl Write for Breaks {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        assert!(!self.0.load(Ordering::SeqCst), "writer bug");
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 버려질 때 panic하는 writer의 guard.
struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        panic!("guard bug");
    }
}

struct Service {
    name: &'static str,
    stopped: Arc<Mutex<Vec<&'static str>>>,
}

impl HostedService for Service {
    fn name(&self) -> &str {
        self.name
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        self.stopped.lock().expect("lock").push(self.name);
        Box::pin(async { Err("not clean".into()) })
    }
}

#[tokio::test]
async fn a_log_writer_that_panics_does_not_cut_the_stop() {
    let stopped = Arc::new(Mutex::new(Vec::new()));
    let breaks = Breaks::default();
    let writer = breaks.clone();
    let host = Host::builder("log-panics")
        .content_root(empty_root("log-panics"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer_with_guard(move |_| Ok((move || writer.clone(), Guard)))
        .configure_services({
            let stopped = Arc::clone(&stopped);
            move |_, services| {
                for name in ["first", "last"] {
                    let stopped = Arc::clone(&stopped);
                    services.add(Service { name, stopped });
                }
                Ok(())
            }
        })
        .build()
        .expect("host builds");

    let result = host
        .run_until(async move { breaks.0.store(true, Ordering::SeqCst) })
        .await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(*stopped.lock().expect("lock"), ["last", "first"]);
}
