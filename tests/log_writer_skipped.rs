//! 프로세스에 구독자가 이미 있으면 `log_writer_from`의 함수를 부르지 않는다(파일·폴더·쓰기 스레드를
//! 만들지 않게). 전역 구독자는 프로세스에 한 번만 켜지므로 따로 된 시험 바이너리에 둔다.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use host::Host;

#[test]
fn an_existing_subscriber_means_the_writer_is_never_made() {
    tracing_subscriber::fmt().with_writer(std::io::sink).init();
    let made = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&made);
    let root =
        std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("host-log-writer-skipped");
    std::fs::create_dir_all(&root).expect("test dir");

    Host::builder("log-writer-skipped")
        .content_root(root)
        .env_vars(Vec::<(String, String)>::new())
        .log_writer_from(move |_| {
            flag.store(true, Ordering::SeqCst);
            Ok(std::io::sink)
        })
        .build()
        .expect("host builds");

    assert!(
        !made.load(Ordering::SeqCst),
        "the writer was made and thrown away"
    );
}
