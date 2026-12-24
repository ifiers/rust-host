//! 로그 writer를 설정을 읽은 뒤 고른다: 파일 경로·크기 한도 같은 값을 설정에서 읽어
//! writer를 만든다. 틀린 설정이면 시작을 거부한다.
//!
//! 전역 구독자는 프로세스에 한 번만 켜지므로 이 시험은 따로 된 시험 바이너리에 둔다.

use std::io::Write;
use std::sync::{Arc, Mutex};

use host::{Host, HostError, Options};
use serde::Deserialize;

/// 앱이 정한 로그 출력 옵션(예: 줄 앞에 붙일 꼬리표와 한 줄 크기 한도).
#[derive(Debug, Deserialize)]
struct LogFileOptions {
    tag: String,
    max_line: usize,
}

impl Options for LogFileOptions {
    const SECTION: &'static str = "log_file";

    fn validate(&self) -> Result<(), String> {
        if self.max_line == 0 {
            return Err("max_line must be positive".to_owned());
        }
        Ok(())
    }
}

/// 한 줄 한도를 넘는 글은 잘라 적는 writer.
#[derive(Clone)]
struct Capped {
    tag: String,
    max_line: usize,
    out: Arc<Mutex<Vec<u8>>>,
}

impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut out = self.out.lock().expect("lock");
        out.extend_from_slice(self.tag.as_bytes());
        out.extend_from_slice(&bytes[..bytes.len().min(self.max_line)]);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn root(name: &str) -> std::path::PathBuf {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&root).expect("test dir");
    root
}

#[test]
fn the_log_writer_can_be_chosen_from_configuration() {
    let out = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&out);

    // 틀린 설정이면 writer를 만들지 않고 시작을 거부한다(구독자도 켜지지 않는다).
    let refused = Host::builder("log-writer-config")
        .content_root(root("host-log-writer-config-bad"))
        .env_vars(Vec::<(String, String)>::new())
        .args(["--log_file.tag=x", "--log_file.max_line=0"])
        .log_writer_from(|cx| {
            let _options: LogFileOptions = cx.options()?;
            Ok(std::io::sink)
        })
        .build();
    assert!(
        matches!(
            &refused,
            Err(HostError::Options {
                section: "log_file",
                ..
            })
        ),
        "{:?}",
        refused.err()
    );

    Host::builder("log-writer-config")
        .content_root(root("host-log-writer-config"))
        .env_vars(Vec::<(String, String)>::new())
        .args(["--log_file.tag=[cfg] ", "--log_file.max_line=4096"])
        .log_writer_from(move |cx| {
            let options: LogFileOptions = cx.options()?;
            let writer = Capped {
                tag: options.tag,
                max_line: options.max_line,
                out: sink,
            };
            Ok(move || writer.clone())
        })
        .build()
        .expect("host builds");

    let text = String::from_utf8(out.lock().expect("lock").clone()).expect("utf-8");
    assert!(text.starts_with("[cfg] "), "got: {text:?}");
    assert!(text.contains("host built"), "got: {text:?}");
}
