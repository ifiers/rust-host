//! 진짜 프로세스에서만 드러나는 것: 프로세스 환경 변수, 종료 신호, 종료 코드.
//!
//! 시험마다 이 실행 파일을 자식으로 다시 띄워 같은 시험만 돌린다. 자식은 `CHILD`를 보고 앱 노릇을 한다.

// 자식이 부모에게 표준 출력으로 알린다.
#![allow(clippy::print_stdout)]

mod common;

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use common::empty_root;
use host::{BoxError, BoxFuture, Host, HostError, HostedService, StartContext, StopContext};

const CHILD: &str = "HOST_TEST_CHILD_ROOT";

/// 자식이면 설정 폴더.
fn child_root() -> Option<OsString> {
    std::env::var_os(CHILD)
}

fn child(test: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .args([test, "--exact", "--nocapture"])
        .env(CHILD, empty_root(test))
        .stdout(Stdio::piped());
    command
}

#[test]
fn settings_come_from_the_process_environment() {
    if let Some(root) = child_root() {
        let host = Host::builder("env").content_root(root).build().unwrap();
        println!("grace {:?}", host.shutdown_timeout());
        return;
    }

    let output = child("settings_come_from_the_process_environment")
        .env("APP__HOST__SHUTDOWN_TIMEOUT_SECS", "7")
        .env("APP_ENVIRONMENT", "Staging")
        .env("NOT_OURS", not_unicode())
        .output()
        .expect("run the child");

    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("grace 7s"), "{text}");
    assert!(text.contains(r#"environment="Staging""#), "{text}");
}

#[test]
fn a_setting_that_is_not_unicode_refuses_to_start() {
    if let Some(root) = child_root() {
        let error = Host::builder("env").content_root(root).build().err();
        assert!(matches!(&error, Some(HostError::Config(_))), "{error:?}");
        println!("refused: {}", error.expect("an error"));
        return;
    }

    for name in ["APP__SAMPLE__NAME", "app__sample__name", "APP_ENVIRONMENT"] {
        let output = child("a_setting_that_is_not_unicode_refuses_to_start")
            .env(name, not_unicode())
            .output()
            .expect("run the child");

        let text = String::from_utf8_lossy(&output.stdout).to_lowercase();
        assert!(output.status.success(), "{name}: {text}");
        let refused = format!("environment variable {} is not valid", name.to_lowercase());
        assert!(text.contains(&refused), "{name}: {text}");
    }
}

#[cfg(unix)]
fn not_unicode() -> OsString {
    std::os::unix::ffi::OsStringExt::from_vec(vec![b'a', 0xFF])
}

#[cfg(windows)]
fn not_unicode() -> OsString {
    std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800])
}

/// 멈추면서 파일에 이름을 적는다. 표준 출력이 닫힌 뒤에도 부모가 볼 수 있다.
struct Notes(&'static str, std::path::PathBuf);

impl HostedService for Notes {
    fn name(&self) -> &str {
        self.0
    }
    fn start<'a>(&'a mut self, _: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async {
            tracing::info!("the service logs too");
            std::fs::write(self.1.join(self.0), "stopped")?;
            Ok(())
        })
    }
}

/// `app 2>&1 | tee log`에서 `tee`가 먼저 끝난 것과 같다. 기록은 버려지지만 서비스는 모두 멈춘다.
#[test]
fn closed_output_pipes_do_not_keep_the_services_from_stopping() {
    if let Some(root) = child_root() {
        let host = Host::builder("closed-pipes")
            .content_root(&root)
            .configure_services(|_, services| {
                services.add(Notes("first", root.clone().into()));
                services.add(Notes("last", root.into()));
                Ok(())
            })
            .build()
            .unwrap();
        let (closed, both_closed) = tokio::sync::oneshot::channel::<()>();
        // 부모는 출력을 읽는 쪽을 모두 닫은 뒤 표준 입력을 닫는다.
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_line(&mut String::new());
            drop(closed);
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime
            .block_on(host.run_until(async { drop(both_closed.await) }))
            .unwrap();
        return;
    }

    let root = empty_root("closed-pipes");
    let mut app = child("closed_output_pipes_do_not_keep_the_services_from_stopping")
        .env(CHILD, &root)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run the child");
    let mut lines = BufReader::new(app.stdout.take().expect("piped")).lines();
    let started = lines.any(|line| line.expect("utf-8").contains("application started"));
    assert!(started);
    drop((lines, app.stderr.take()));
    drop(app.stdin.take());

    // 시험 틀도 닫힌 출력에 쓰다 실패하므로 종료 코드는 보지 않는다.
    app.wait().expect("wait");
    for name in ["last", "first"] {
        assert!(root.join(name).exists(), "{name} did not stop");
    }
}

/// SIGTERM에 정상 종료하고, 멈추는 동안 또 온 SIGTERM은 무시한다. Windows의 콘솔 신호는 안전한 코드로
/// 보낼 수 없어 자동 시험이 없다.
#[cfg(unix)]
#[test]
fn a_termination_signal_stops_the_host_gracefully() {
    use std::time::Duration;

    if let Some(root) = child_root() {
        let host = Host::builder("signal")
            .content_root(root)
            .configure_services(|_, services| {
                services.add(host::background("worker", |stopping| async move {
                    stopping.cancelled().await;
                    println!("worker stopping");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    println!("worker done");
                    Ok(())
                }));
                Ok(())
            })
            .build()
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(host.run()).unwrap();
        return;
    }

    let mut app = child("a_termination_signal_stops_the_host_gracefully")
        .spawn()
        .expect("run the child");
    let pid = app.id().to_string();
    let terminate = || {
        let sent = Command::new("kill").args(["-TERM", &pid]).status();
        assert!(sent.expect("run kill").success());
    };
    let mut text = String::new();
    for line in BufReader::new(app.stdout.take().expect("piped")).lines() {
        let line = line.expect("utf-8");
        if line.contains("application started") || line.contains("worker stopping") {
            terminate();
        }
        text.push_str(&line);
        text.push('\n');
    }

    assert!(app.wait().expect("wait").success(), "{text}");
    for expected in [
        "shutdown signal received",
        "worker done",
        "application stopped",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in: {text}");
    }
}
