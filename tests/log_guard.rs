//! 돌리지 않고 버린 호스트도 writer의 guard가 낸 panic을 밖으로 내지 않는다.
//!
//! 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::empty_root;
use host::Host;

/// 버려질 때 panic하는 writer의 guard.
struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        panic!("guard bug");
    }
}

#[test]
fn dropping_a_host_that_never_ran_does_not_let_a_guard_panic_out() {
    let dropped = Arc::new(AtomicBool::new(false));
    let guard = Guard(Arc::clone(&dropped));
    let host = Host::builder("log-guard")
        .content_root(empty_root("log-guard"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer_with_guard(move |_| Ok((std::io::sink, guard)))
        .build()
        .expect("host builds");

    drop(host);

    assert!(dropped.load(Ordering::SeqCst));
}
