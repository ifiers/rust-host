//! 로그 출력 자리: 앱이 준 writer로 호스트의 기록이 간다(파일·돌려 쓰기는 앱이 고른 라이브러리 몫).
//!
//! 전역 구독자는 프로세스에 한 번만 켜지므로 이 시험은 따로 된 시험 바이너리에 둔다.

use std::io::Write;
use std::sync::{Arc, Mutex};

use host::Host;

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

#[test]
fn host_logs_go_to_the_writer_the_app_gives() {
    let captured = Captured::default();
    let writer = captured.clone();
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("host-log-writer");
    std::fs::create_dir_all(&root).expect("test dir");

    Host::builder("log-writer")
        .content_root(root)
        .env_vars(Vec::<(String, String)>::new())
        .log_writer(move || writer.clone())
        .build()
        .expect("host builds");

    let text = String::from_utf8(captured.0.lock().expect("lock").clone()).expect("utf-8");
    assert!(text.contains("host built"), "got: {text:?}");
    assert!(
        !text.contains('\u{1b}'),
        "no colour codes in a writer: {text:?}"
    );
}
