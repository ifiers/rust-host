//! 시험 바이너리들이 함께 쓰는 도우미.

// 시험 바이너리마다 따로 컴파일되어, 일부만 쓰는 바이너리에서는 나머지가 안 쓰인 것으로 보인다.
#![allow(dead_code)]

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// 쓴 것을 모아 두는 로그 writer.
#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    /// 지금까지 쓴 글.
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().expect("lock").clone()).expect("utf-8")
    }
}

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 일어난 일을 차례로 적는다.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    /// 한 줄 적는다.
    pub fn push(&self, line: impl Into<String>) {
        self.0.lock().expect("lock").push(line.into());
    }

    /// 지금까지 적은 것.
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().expect("lock").clone()
    }
}

/// 비어 있는 새 설정 폴더(`target/tmp` 아래). 부를 때마다 다른 폴더다. 이름이 같아도 함께 도는 시험이
/// 서로의 폴더를 지우지 않는다.
pub fn empty_root(name: &str) -> PathBuf {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("host-{name}-{call}"));
    // 앞서 돌린 시험이 남긴 것을 지운다.
    if root.exists() {
        std::fs::remove_dir_all(&root).expect("clear the old test dir");
    }
    std::fs::create_dir_all(&root).expect("test dir");
    root
}
