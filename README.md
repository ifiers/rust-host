# host

앱 하나의 시작부터 끝까지를 맡는 Rust 라이브러리다. .NET Generic Host(`Microsoft.Extensions.Hosting`)의 수명 모델을 tokio 위에 옮겼다.

- **설정**: 기본값, JSON 파일, 환경 변수, 명령줄을 층층이 읽고 타입 있는 옵션으로 검증한다. 틀리면 시작하지 않는다.
- **로깅**: 설정에서 `tracing` 구독자를 켠다.
- **서비스**: 등록한 순서대로 시작하고 역순으로 멈춘다. 서비스마다 실패 정책과 멈춤 마감을 정할 수 있다.
- **종료**: Ctrl+C, SIGTERM, Windows 콘솔 닫기에 유예를 두고 정상 종료한다.

HTTP 같은 전송과 앱의 도메인은 모른다. 웹 서버도, 큐 수신기도, 한 번 돌고 끝나는 배치도 같은 서비스로 등록한다.

## 설치

crates.io에는 없다. git 태그로 받는다. crates.io의 `host`는 다른 crate다.

```toml
[dependencies]
host = { git = "https://github.com/ifiers/rust-host", tag = "v0.1.0" }
```

Rust 1.100 이상이 필요하다. `Cargo.lock`을 커밋하면 태그가 가리키는 커밋이 고정된다.

## 예

1초마다 기록을 남기고, 종료 신호를 받으면 멈추는 앱이다. `serde`(`derive`), `tokio`(`macros`, `rt-multi-thread`, `time`), `tracing`을 함께 쓴다.

```rust,no_run
use std::error::Error;
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use host::{Host, HostError, Options};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TickOptions {
    interval_ms: u64,
}

impl Default for TickOptions {
    fn default() -> Self {
        Self { interval_ms: 1000 }
    }
}

impl Options for TickOptions {
    const SECTION: &'static str = "tick";

    fn validate(&self) -> Result<(), String> {
        if self.interval_ms == 0 {
            return Err("interval_ms must be at least 1".into());
        }
        Ok(())
    }
}

fn build() -> Result<Host, HostError> {
    Host::builder("ticker")
        .args(std::env::args().skip(1))
        .configure_services(|cx, services| {
            let options: TickOptions = cx.options()?;
            let interval = Duration::from_millis(options.interval_ms);
            services.add(host::background("ticker", move |stopping| async move {
                while !stopping.is_cancelled() {
                    tracing::info!("tick");
                    tokio::select! {
                        () = stopping.cancelled() => {}
                        () = tokio::time::sleep(interval) => {}
                    }
                }
                Ok(())
            }));
            Ok(())
        })
        .build()
}

#[tokio::main]
async fn main() -> ExitCode {
    let host = match build() {
        Ok(host) => host,
        Err(error) => return fail(&error),
    };
    let lifetime = host.lifetime();
    match host.run().await {
        Ok(()) => ExitCode::from(lifetime.exit_code()),
        Err(error) => fail(&error),
    }
}

/// 오류를 원인 사슬까지 찍고 종료 코드를 고른다.
fn fail(error: &HostError) -> ExitCode {
    let mut text = format!("error: {error}");
    let mut cause = error.source();
    while let Some(inner) = cause {
        text.push_str(&format!(": {inner}"));
        cause = inner.source();
    }
    // `eprintln!`은 표준 오류가 닫혀 있으면 panic해 종료 코드가 101이 된다.
    let _ = writeln!(std::io::stderr(), "{text}");
    ExitCode::from(error.exit_code())
}
```

```console
$ ticker --tick.interval_ms=200 --logging.level=debug
$ APP__TICK__INTERVAL_MS=200 ticker
$ ticker --tick.interval_ms=0
2027-01-02T00:00:00.000000Z ERROR service registration failed error=bad options in section `tick`: interval_ms must be at least 1
error: bad options in section `tick`: interval_ms must be at least 1
```

`start`와 `stop`을 따로 정해야 하는 서비스는 `HostedService` 트레이트를 구현한다. 자세한 약속은 `cargo doc --open`으로 본다.

## 멈추는 순서

나중에 등록한 서비스부터 하나씩 멈춘다. 서비스의 멈춤 토큰(`stopping`)은 자기 차례에 취소되고, 그 서비스의 `stop`이 끝나야 다음 서비스의 차례가 온다. 그래서 큐 배달을 요청 수신보다 먼저 등록하면, 수신이 마지막 요청을 마칠 때까지 배달이 일하고, 그 뒤 남은 것을 비우고 끝난다.

- 멈추는 시간은 서비스별로 더해진다. 한 서비스가 전체 유예(`host.shutdown_timeout_secs`)를 다 써서 앞 서비스의 차례를 막지 않게, 오래 걸릴 수 있는 서비스는 `services.add_with(서비스, ServiceOptions::default().stop_timeout(..))`로 마감을 정한다. 마감이 지나면 1초 더 기다린 뒤 다음 서비스로 넘어간다.
- 마감 뒤의 1초도 넘긴 `stop` 호출은 그 자리에서 버려진다. 서비스가 띄운 일(`host::background`의 일 포함)은 버리지 않고, `run`이 전체 유예까지 기다린 뒤 돌아온다.
- 전체 유예가 다 되면 순서를 지키지 않고 남은 서비스를 한꺼번에 멈추며, 1초 더 기다린 뒤 돌아온다.
- `StartContext::spawn`으로 직접 띄운 일은 그 서비스의 `stop`이 기다려야 순서가 지켜진다. `host::background`는 스스로 기다린다.
- 서비스가 panic해도 나머지는 순서대로 멈춘다. `start`와 `stop`의 panic은 `Err`를 돌려준 것과 같다. 다만 `panic = "abort"`로 빌드하면 잡을 수 없어 프로세스가 바로 끝난다.
- `.await` 없이 스레드를 막는 코드는 마감과 유예가 끊지 못한다. 막는 일은 `spawn_blocking`으로 띄운다.

## 설정

뒤의 것이 앞의 것을 이긴다.

1. `.default_value("섹션.키", "값")`
2. `appsettings.json`
3. `appsettings.<환경>.json`
4. 환경 변수 `APP__섹션__키`
5. 명령줄 `--섹션.키=값`

- 파일은 없어도 된다. 현재 폴더에서 찾고, `.content_root(폴더)`로 바꾼다.
- 환경 이름은 `--environment=이름`이나 `APP_ENVIRONMENT`에서 읽고, 없으면 `Production`이다. `development`, `staging`, `production`은 어떤 대소문자로 적어도 `Development`, `Staging`, `Production`이 되므로 파일 이름은 `appsettings.Production.json`처럼 적는다.
- 환경 변수의 머리 `APP`은 `.env_prefix("이름")`으로 바꾼다.
- 비밀값은 파일 대신 환경 변수로 준다.
- 옵션의 섹션과 필드 이름은 소문자 snake_case로 둔다. 1·4·5의 키는 소문자로 바뀌므로 `maxItems` 같은 필드에는 닿지 않는다. 위의 예처럼 `deny_unknown_fields`를 두면 그런 값을 거부한다.
- 명령줄을 넘기는 `std::env::args()`는 유니코드가 아닌 인자가 있으면 panic한다(종료 코드 101).

호스트가 스스로 읽는 키는 둘이다.

| 키 | 기본값 | 뜻 |
|---|---|---|
| `host.shutdown_timeout_secs` | `10` | 멈춤 전체의 유예(초, 1~300) |
| `logging.level` | `info` | `tracing_subscriber`의 `EnvFilter` 지시문. 쉼표로 나눈 것마다 레벨이 있어야 한다: `info,my_app=debug` |

아래처럼 틀린 설정은 조용히 넘기지 않고 시작을 거부한다(종료 코드 2).

- 섹션 `host`와 `logging`에 위의 표에 없는 키가 있다(`host.name`, `logging.file`). 두 섹션에는 앱의 키를 둘 수 없고, `.logging(false)`여도 같다.
- `logging.level`이 비었거나(`.logging(false)`면 지시문은 검사하지 않는다) 레벨이 없는 낱말이 있다(`warning`, `my_app`). 한 모듈을 모두 켜려면 `info,my_app=trace`라고 적는다. 기본 레벨(`info`) 없이 `my_app=trace`만 적으면 호스트의 `ERROR`를 포함해 나머지 기록이 모두 꺼진다. `[span]` 지시문은 레벨이 없어도 된다.
- `host.shutdown_timeout_secs`가 1~300의 정수가 아니다.
- 파일의 섹션 이름이 대소문자만 다르다(`logging` 대신 `"Logging"`). 또는 섹션 자리에 객체가 아닌 것을 적었다(`"host": []`).
- 환경 이름이 비었거나 앞뒤에 공백이 있다. 또는 환경 이름을 읽지 않는 곳에 적었다: `APP__ENVIRONMENT`(밑줄은 하나다), 파일의 `"environment"`, `.default_value("environment", ..)`.
- `appsettings*.json`이 있지만 읽을 수 없거나(대상이 없는 링크 포함) UTF-8이나 JSON이 아니다. 대소문자만 다른 이름의 파일만 있다(Linux의 `appsettings.production.json`). 또는 `.content_root(폴더)`로 준 폴더가 없다.
- 파일의 한 객체에 같은 키를 두 번 적었다.
- 명령줄 인자가 `--섹션.키=값`이나 `--섹션.키 값` 모양이 아니다(`serve`, 값이 없는 `--verbose`). 또는 명령줄이나 `.default_value`의 키를 키로 읽을 수 없다(`--a.=1`).
- 환경 변수 `APP__..`의 이름이나 값, 또는 `APP_ENVIRONMENT`의 값이 유니코드가 아니다.
- 환경 변수 `APP__..`의 나머지를 키로 읽을 수 없다(`APP__TICK__INTERVAL_MS__`). 또는 두 환경 변수가 같은 키를 뜻한다(`APP__A__B`와 `APP__A.B`).
- 키의 배열 자리를 `[0]`처럼 적지 않았거나(`[00]`, `[-1]`) 9999보다 크게 적었다.
- 한 파일 안에서, 또는 환경 변수끼리, 명령줄끼리, `.default_value`끼리 한 키를 값, 섹션, 배열 가운데 둘 이상으로 적었다(`--a=1 --a.b=2`). 파일에서 객체나 배열로 적은 키를 점이나 자리로 더 적은 것도 같다(`{ "a": { "b": 1 }, "a.c": 2 }`).

기록은 표준 출력으로 나간다. 터미널이면 색을 쓰고, 환경 변수 `NO_COLOR`가 있으면 쓰지 않는다. 파일로 보내려면 `log_writer`, `log_writer_from`, `log_writer_with_guard` 가운데 하나를 쓴다. 쓰지 못한 기록(닫힌 파이프, 꽉 찬 디스크)은 알림 없이 버리고 앱은 계속 돈다.

## 종료 코드

호스트는 프로세스를 직접 끝내지 않는다. 위의 예처럼 `main`이 아래 값으로 끝낸다.

| 코드 | 언제 | 어디서 |
|---|---|---|
| 0 | 종료 신호나 `stop_application()`으로 멈춤 | `Lifetime::exit_code()` |
| 1 | 등록 단계나 서비스의 시작이 실패했거나, 서비스가 띄운 일이 실패함 | `HostError::exit_code()` |
| 2 | 설정이나 옵션이 틀려 시작하지 않음 | `HostError::exit_code()` |
| 앱이 정한 코드 | `stop_with(까닭, 코드)`로 멈춤. 1·2와 겹치지 않게 64 이상을 권한다 | `Lifetime::exit_code()` |

- 서비스의 `stop`이 `Err`를 돌려주거나 panic한 것, 유예 안에 끝나지 않은 것은 `warn`으로만 남고 종료 코드를 바꾸지 않는다.
- 등록·시작·띄운 일의 실패는 `HostError`의 글에 원인이 나오지 않는다. 위의 예처럼 `source` 사슬까지 찍는다.
- 종료 신호로 멈추는 동안 신호가 또 오면(두 번째 Ctrl+C 등) Windows는 남은 멈춤을 기다리지 않고 프로세스를 끝내고, Unix는 무시한다. `stop_with`나 실패로 멈추는 동안 온 신호는 어디서나 무시하고 유예 안에서 마저 멈춘다. 단 Windows의 창 닫기·로그오프·시스템 종료는 무시해도 OS가 몇 초 뒤 프로세스를 끝낸다. Unix에서 바로 끝내려면 SIGKILL을 보낸다.
- `run`이 돌아온 뒤에도 tokio 런타임은 `spawn_blocking`으로 띄운 일(`tokio::io::stdin()`의 읽기 포함)이 끝나기를 기다린다. 그런 일이 있는 앱은 런타임을 직접 만들고(`enable_all()`이 필요하다) `Runtime::shutdown_timeout`으로 끝낸다.

이 버전에서 알려진 문제는 [CHANGELOG](CHANGELOG.md)에 있다.

## 버전 규칙

- [Cargo SemVer 호환 지침](https://doc.rust-lang.org/cargo/reference/semver.html)을 따른다. 1.0 전에는 깨는 변경이 MINOR, 나머지가 PATCH다.
- 공개된 이름과 시그니처뿐 아니라 설정 키, 종료 코드, 기록 줄도 계약으로 본다.
- `rust-version`이나 `[dependencies]`를 바꾸면 새 버전을 낸다. 시험에만 쓰는 의존(`[dev-dependencies]`)은 아니다.
- 태그는 `v<MAJOR>.<MINOR>.<PATCH>`다. main에 병합한 뒤에만 달고, 단 태그는 옮기거나 지우지 않는다. 틀렸으면 다음 버전을 낸다.
- 바뀐 것은 [CHANGELOG](CHANGELOG.md)에 적고, 깨는 변경에는 옮기는 법을 적는다.

내는 순서: `Cargo.toml`의 `version`을 올리고(`cargo check`로 `Cargo.lock`도 맞춰 함께 커밋) CHANGELOG를 쓴 PR을 병합 → main에서 `scripts/check.ps1 -Tag v<버전>` 통과 → 그 태그를 달고 push.

## 개발

Rust는 [rustup](https://rustup.rs)으로 깐다. 버전은 `rust-toolchain.toml`이 정한다.

```console
# Windows
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\check.ps1
# Linux, macOS (PowerShell 7)
pwsh scripts/check.ps1
```

버전 검사 → `cargo fmt --check` → `cargo clippy -D warnings` → `cargo test`를 차례로 돌리고, 모두 통과하면 끝 코드 0이다. CI는 Windows와 Linux(Ubuntu)에서 돌고, macOS는 자동으로 확인하지 않는다. 설계 결정은 [docs/adr/](docs/adr/README.md)에 있다.

## 라이선스

다음 두 라이선스 가운데 원하는 것을 골라 쓸 수 있다.

- Apache License 2.0 ([LICENSE-APACHE](LICENSE-APACHE) 또는 <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT 라이선스 ([LICENSE-MIT](LICENSE-MIT) 또는 <https://opensource.org/licenses/MIT>)

## 기여

따로 분명히 밝히지 않는 한, Apache-2.0 라이선스에 정의된 대로 이 저장소에 포함해 달라고 일부러 제출한 기여는 다른 조건 없이 위와 같이 이중으로 라이선스된다.
