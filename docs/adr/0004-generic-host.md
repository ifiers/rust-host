# 0004. 앱 수명은 .NET Generic Host를 옮긴 작은 호스트가 맡는다

- 상태: 채택
- 날짜: 2026-12-13, 개정 2026-12-14, 2027-01-02

## 맥락

앱마다 `main`에 흩어지는 수명 코드(설정 읽기, 로깅 켜기, 시작 순서, 종료 신호, 정리)를 한 곳에 모으려 한다. 본으로 삼은 것은 .NET Generic Host다. 필요한 범위는 여섯 가지다.

1. 호스트 빌더: 설정·로깅·조립·서비스 등록을 한 곳에서 하고 build → run.
2. 호스티드 서비스: start/stop 트레이트 하나로 HTTP 서버, 메시지 수신기, 백그라운드 워커를 모두 등록한다. 호스트는 전송을 모른다.
3. 수명: 등록 순서대로 시작하고 역순으로 멈춘다. Ctrl+C·SIGTERM(Windows는 콘솔 닫기 포함)에 정상 종료하고, 종료 유예가 있다. 서비스 실패 정책을 두고, 취소 토큰을 서비스마다 준다.
4. 설정: 기본값 → 설정 파일 → 환경별 파일 → 환경 변수 → 명령줄 순의 계층, 환경 이름, 타입 있는 옵션과 시작 시 검증.
5. 로깅: `tracing` 구독자를 호스트가 설정에서 구성한다.
6. 조립: 생성자 주입으로 짠 앱을 빌더의 등록 단계에서 잇는다. 실행 시점 DI 컨테이너는 두지 않는다.

크레이트를 고른 기준:

- 직접 짜기 전에 검증된 크레이트를 먼저 본다.
- 종료 신호는 `CancellationToken`으로 내려보내고, task 묶음은 `TaskTracker`로 잡는다.
- 언제 끝낼지 → 모두에게 알리기 → 시간 상한 안에서 기다리기, 세 단계로 끝낸다.

crates.io에서 2026-12-13에 본 후보는 `config` 0.15.27, `figment` 0.10.19, `tokio-util` 0.7.20(`CancellationToken`·`TaskTracker`), `tokio-graceful-shutdown` 0.20.0이다.

## 결정

전송·도메인·미디에이터를 모르는 라이브러리 크레이트 `host`를 둔다.

1. **빌더**: `Host::builder(이름)`에서 시작한다.
   - `.args(명령줄)`, `.content_root(폴더)`, `.env_prefix("APP")`, `.default_value(키, 값)`을 받는다.
   - `.configure_services(|cx, services| ..)`의 닫힘이 등록 단계다. 여러 번 부르면 부른 순서대로 모두 돈다(뒤의 것이 앞의 것을 바꾸지 않는다). 그 안에서 `cx.options::<T>()`로 옵션을 읽고, 앱을 조립하고, `services.add(..)`로 서비스를 등록한다. 호스트는 조립 결과인 서비스만 받는다.
   - `.build()` 순서: 설정 계층 읽기 → 로깅 켜기 → 등록 단계. 잘못된 설정·옵션이면 `Err`이고, 실행 파일은 종료 코드 2로 시작을 거부한다. 등록 단계의 실패는 원인 사슬까지 기록한 뒤 돌려주고, 닫힘이 `HostError::Services`에 담은 원인은 `source`로 남는다.
2. **호스티드 서비스**: `trait HostedService { fn name(); fn start(&mut self, StartContext); fn stop(&mut self, StopContext); }`. `start`와 `stop`은 `BoxFuture`를 돌려준다.
   - `StartContext`는 서비스마다 자식 `CancellationToken`(`stopping`, 멈출 때 그 서비스의 `stop` 직전에 취소)을 준다.
   - `StartContext::spawn(이름, 미래값)`은 오래 도는 일을 호스트의 `TaskTracker`에 올린다. 그 일이 `Err`를 내거나 panic하면 실패로 알린다. `stop`이 기다리지 않은 일은 앞 서비스가 멈추는 동안에도 돌 수 있으므로, 순서가 필요하면 `stop`에서 기다린다. 돌려준 손잡이로 abort한 일도 정리가 끝날 때까지 기다린다.
   - `StopContext`는 종료 유예가 다 되면 취소되는 `deadline` 토큰을 준다.
   - 등록할 때 `services.add_with(서비스, ServiceOptions::default().on_failure(..).stop_timeout(..))`로 서비스마다 실패 정책과 멈춤 마감을 정한다. 멈춤 마감을 넘기면 그 서비스의 `deadline`만 먼저 취소하고 1초(`HURRY`) 더 기다린 뒤 `warn`을 남기고, 끝나지 않은 `stop`을 버리고 다음 서비스로 간다. 전체 유예는 그대로 걸린다. 마감이 묶는 것은 `stop` 호출이고, 서비스가 띄운 일은 마지막에 전체 유예 안에서 기다린다.
   - 백그라운드 워커는 `host::background(이름, |stopping| async { .. })` 한 줄로 만든다(.NET `BackgroundService`).
3. **수명**: `Host::run()`은 다음 순서로 돈다.
   - 먼저 종료 신호를 듣기 시작하고, 등록 순서대로 `start`를 `await`한다. 하나라도 `Err`를 돌려주거나 panic하면 이미 시작한 것을 역순으로 멈추고 `Err`(`HostError::Start`)를 돌려준다. 서비스가 돌려준 원인 오류는 `source`로 남아 실행 파일이 원인 사슬에서 영구 실패와 일시 실패를 가를 수 있다.
   - 시작하는 동안에도 종료 신호·멈춤 요청·`StopHost` 실패를 듣는다. 오래 걸리는 `start`(마이그레이션, 원격 준비) 중에 오면 그 `start`를 버리고, 그 서비스를 포함해 시작에 들어간 것을 역순으로 멈춘다. 그래서 `stop`은 `start`가 끝나지 않았어도 견뎌야 한다(시작 중 묶은 소켓, 띄운 일을 놓는다). 마지막 서비스가 `start`에서 `stop_with`를 불렀으면 `application started`를 남기지 않는다.
   - 시작 중 종료 코드를 정하는 약속: `start`에서 `cx.lifetime().stop_with(까닭, 코드)`를 부르고 `Ok`를 돌려준다. 뒤 서비스는 시작하지 않고, `run`은 `Ok`, `lifetime.exit_code()`는 그 코드다. 예: 데이터베이스 스키마가 이 빌드보다 새로우면 78(감시자가 다시 띄우지 않기로 한 코드), 일시 실패는 `Err`로 돌려 1. 누구든 0이 아닌 코드를 먼저 정했으면 그 뒤의 시작 실패는 기록만 하고 그 코드로 끝난다.
   - 모두 시작하면 `application started`를 남긴다.
   - 종료 신호, `StopHost` 정책 서비스의 실패, `lifetime.stop_application()`·`lifetime.stop_with(까닭, 종료 코드)` 가운데 하나를 기다린다. 앱이 정한 종료 코드는 `run`이 `Ok`로 돌아온 뒤 `lifetime.exit_code()`로 읽어 실행 파일이 그대로 끝낸다(.NET `Environment.ExitCode`). 멈춤은 처음 정한 까닭이 이긴다: 종료 신호나 시작 실패, 서비스 실패로 멈추기 시작한 뒤의 `stop_with`는 코드를 바꾸지 않는다. 서비스가 띄운 일의 실패는 호스트가 알아본 때부터 친다(거의 함께 온 `stop_with`가 이길 수 있고, 그러면 실패는 기록만 한다). 실행 파일이 1·2를 쓰므로 앱의 코드는 64 이상으로 고른다.
   - 멈춤을 시작한다. 역순으로 한 서비스씩 그 서비스의 `stopping` 토큰을 취소하고 `stop`을 `await`한 뒤, `TaskTracker`를 닫고 기다린다. 그래서 먼저 등록한 워커는 뒤 서비스가 다 멈출 때까지 일한다. 멈추는 시간이 서비스별로 더해지므로, 오래 걸릴 수 있는 서비스에는 `stop_timeout`을 정해 혼자 유예를 다 쓰지 않게 한다. 시작하지 못한 서비스는 `stop`을 부르지 않고 `stopping`만 바로 취소한다. 이 전체에 유예(`host.shutdown_timeout_secs`, 기본 10초) 상한이 있다. 넘으면 순서를 지키지 않고, 모든 `stopping`과 `deadline`을 취소하고 차례가 오지 않은 서비스의 `stop`도 한꺼번에 불러 서두르라고 알리고 1초(`HURRY`) 더 기다린 뒤, 그래도 남은 서비스와 일(`서비스/일`)의 이름을 `warn`으로 남기고 돌아온다. 유예가 다 되자마자 멈춤 미래값을 버리면 서비스가 `deadline`을 볼 틈이 없어 이 1초를 둔다(시험 `shutdown_gives_up_after_the_grace_and_tells_the_service`).
   - 종료 신호: Ctrl+C. Unix는 SIGTERM도. Windows는 콘솔 닫기·로그오프·시스템 종료와 Ctrl+Break도. Windows가 콘솔 닫기 뒤 프로세스를 끝내기 전 주는 시간은 몇 초뿐이라, 유예가 그보다 길어도 그 안에서 잘린다. 종료 신호로 멈추는 동안 또 온 신호는 듣지 않는다: Windows는 남은 멈춤을 기다리지 않고 프로세스를 끝내고, Unix는 무시한다. 그 밖의 까닭으로 멈추는 동안 온 신호는 어디서나 무시한다. 단 Windows의 콘솔 닫기·로그오프·시스템 종료는 무시해도 OS가 몇 초 뒤 프로세스를 끝낸다.
   - 서비스의 panic은 호스트가 잡는다. `start`의 panic은 `start`의 `Err`와, `stop`의 panic은 `stop`의 `Err`와 같게 다루고(원인 글은 띄운 일처럼 `panicked: ..`), 서비스, 버려진 미래값, 돌려준 오류의 `Drop`에서 난 panic은 기록만 한다. 앱이 고른 구독자나 writer가 panic하거나 쓰지 못해도 그 기록만 버린다. 하나의 panic 때문에 다른 서비스의 `stop`이 빠지면 정상 종료가 깨지기 때문이다. `panic = "abort"`로 빌드한 앱에서는 잡을 수 없다.
   - 시험용 `run_until(미래값)`은 신호 대신 받은 미래값으로 멈춘다. 끝나기 전에 버려지면 `stop`을 부르지 못하므로 `stopping` 토큰만 취소한다.
   - 실패 정책은 서비스마다 `OnFailure::StopHost`(기본, .NET 6 이후 기본과 같음) 또는 `Ignore`다. 실패로 멈추면 `run`은 `Err`, 실행 파일은 종료 코드 1이다. 멈추는 동안 `StopHost` 서비스가 띄운 일이 실패해도(마지막 비우기 등) 같다. 단 앱이 `stop_with`로 0이 아닌 코드를 정한 뒤면 실패는 기록만 하고 그 코드로 끝난다. 띄운 일이 `Ok`로 끝나는 것은 실패가 아니라서 호스트는 계속 돈다(.NET과 같음). 일이 끝나면 앱을 멈춰야 하는 서비스는 `cx.lifetime().stop_with(..)`를 부른다.
4. **설정**: `config` 크레이트로 계층을 쌓는다. 뒤에 쌓은 것이 앞을 이긴다.

   ```text
   .default_value(..) → <content_root>/appsettings.json → appsettings.<환경>.json → 환경 변수 APP__섹션__키 → 명령줄 --섹션.키=값
   ```

   - 파일은 없어도 된다. 있는데 읽지 못하거나(대상이 없는 링크 포함) UTF-8이나 JSON이 아니거나, 한 객체에 같은 키가 두 번 있거나, 대소문자만 다른 이름의 파일만 있거나, `.content_root(폴더)`로 준 폴더가 없으면 시작을 거부한다.
   - 키는 소문자 snake_case이고, 환경 변수·명령줄 키는 소문자로 바꿔 맞춘다. 파일의 섹션 이름이 대소문자만 다르면 무시하지 않고 시작을 거부한다. 섹션 자리에 객체가 아닌 것(배열 등)이 있어도 거부한다. 한 계층에서 `a`와 `a.b`, `a[0]` 가운데 둘 이상을 함께 적은 것도 거부한다(`config`가 해시 순서로 쌓아 실행마다 달라진다). 같은 키를 뜻하는 환경 변수 둘(`APP__A__B`와 `APP__A.B`)와 `[0]`처럼 적지 않은 배열 자리(`[00]`, `[-1]`), 9999보다 큰 배열 자리(`config`가 그 자리까지 배열을 늘린다)도 거부한다.
   - 환경 이름은 `--environment=`나 `APP_ENVIRONMENT`에서 읽고, 없으면 `Production`이다. 비었거나 앞뒤에 공백이 있으면, 또는 읽지 않는 곳(`APP__ENVIRONMENT`, 파일이나 기본값의 키 `environment`)에 적으면 시작을 거부한다. 환경 변수 이름(`APP_ENVIRONMENT`, `APP__섹션__키`)은 대소문자를 가리지 않고, 대소문자만 다른 이름이 둘 다 있으면(Linux) 대문자 쪽이 이긴다. `APP__섹션__키`의 이름이나 값, `APP_ENVIRONMENT`의 값이 유니코드가 아니거나 나머지를 키로 읽을 수 없으면(`APP__A__`) 이름을 어느 철자로 적었든 시작을 거부한다(다른 환경 변수는 보지 않는다). `development`처럼 잘 알려진 이름(`Development`·`Staging`·`Production`)은 대소문자와 상관없이 파일 이름 철자로 맞춘다(대소문자를 가리는 파일 시스템에서 `appsettings.Development.json`을 놓치지 않게).
   - 옵션은 `trait Options: DeserializeOwned { const SECTION; fn validate(&self) -> Result<(), String> }`다. `cx.options::<T>()`가 묶고 검증한다.
   - 비밀값은 설정 파일에 두지 않고 환경 변수로 준다(파일은 저장소에 들어간다).
5. **로깅**: 섹션 `logging`(`level`, `EnvFilter` 지시문, 기본 `info`)으로 `tracing-subscriber`의 fmt 구독자를 켠다. 섹션 `host`와 `logging`은 모르는 키를 거부한다(앱의 키를 둘 수 없다). 레벨이 없는 낱말(`warning`)과 빈 값은 거부한다. `EnvFilter`는 이를 대상 이름으로 보아 `ERROR`까지 꺼진 채 시작하게 하기 때문이다. 터미널일 때만 색을 쓰고 `NO_COLOR`를 따른다. 이미 켜져 있으면(시험) 그대로 둔다.
   - 출력은 기본 표준 출력이다. `.log_writer(writer)`로 바꾸면 그 writer로 색 없이 쓴다. 파일과 돌려 쓰기는 앱이 고른 라이브러리가 맡는다. 서비스로 도는 앱과 컨테이너로 도는 앱이 다르므로 호스트는 돌려 쓰기 정책을 정하지 않는다.
   - 경로·크기 한도·남길 개수를 설정에서 고르려면 `.log_writer_from(|cx| { let o: 앱옵션 = cx.options()?; Ok(writer) })`를 쓴다. 설정 계층을 다 읽은 뒤 등록 단계 전에 한 번 부르고, `Err`면 시작을 거부한다.
   - `tracing_appender::non_blocking`처럼 guard를 주는 writer는 `.log_writer_with_guard(|cx| Ok(non_blocking(file)))`로 넘긴다. 호스트가 guard를 쥐고 있다가 `run`이 마지막 기록("application stopped")을 남긴 뒤에 버린다. 버린 뒤 `main`이 남기는 기록은 그 writer로 가지 않는다. 그것까지 남겨야 하면 `.log_writer_from`으로 writer만 넘기고 guard는 `main`이 쥔다.
6. **조립과의 관계**: 서비스는 필요한 것(포트 어댑터, 옵션)을 등록 단계에서 생성자로 받는다. 호스트에서 꺼내지 않는다. 앱의 조립과 호스트를 잇는 곳은 등록 단계 하나다. 등록 순서가 곧 시작 순서이므로, 남이 기대는 서비스를 먼저 등록한다. 예: 큐 배달을 요청 수신보다 먼저 등록하면 배달이 먼저 준비되고, 멈출 때는 수신이 먼저 멈춘 뒤 배달이 큐를 비운다(배달은 `stopping`이 취소된 뒤 남은 것을 비우고 끝낸다).

### .NET Generic Host 대응표

| .NET (`Microsoft.Extensions.Hosting`) | 이 호스트 | 옮김/버림 이유 |
|---|---|---|
| `Host.CreateApplicationBuilder(args)` / `HostBuilder` | `Host::builder(이름).args(..)` | 옮김 |
| `IHostedService.StartAsync/StopAsync(CancellationToken)` | `HostedService::start/stop` + `StartContext.stopping`·`StopContext.deadline` | 옮김. Rust에는 예외가 없어 `Result` |
| `BackgroundService.ExecuteAsync(stoppingToken)` | `host::background(이름, \|stopping\| ..)` | 옮김. 토큰이 자기 차례(`StopAsync`)에 취소되는 것도 같다 |
| `BackgroundServiceExceptionBehavior`(StopHost/Ignore) | `OnFailure::StopHost`(기본)/`Ignore`, 서비스마다 | 옮김. .NET은 호스트 전체에 하나, 여기는 서비스마다(배달 워커는 멈춤, 부가 워커는 무시처럼 나눌 수 있게) |
| 시작 순서대로 시작, 역순 멈춤 | 같음 | 옮김 |
| `HostOptions.ShutdownTimeout`(기본 30초) | `host.shutdown_timeout_secs`(기본 10초) | 옮김. 기본값만 다르다 |
| `IHostApplicationLifetime`(Started/Stopping/Stopped, `StopApplication`) | `Lifetime`(`stop_application`), 없음 | Started/Stopping/Stopped 알림은 버림. 로그 줄로 충분하다. `StartContext::stopping`은 호스트 전체가 아니라 그 서비스의 차례를 알린다 |
| `ConsoleLifetime`의 신호(SIGINT, SIGTERM, SIGQUIT) | `shutdown_signal`(Ctrl+C, SIGTERM, Windows 콘솔 신호) | 옮김. SIGQUIT은 버림. 코어 덤프를 남기고 바로 끝내는 OS 기본 동작을 둔다 |
| `IConfiguration` 계층(appsettings.json → .{Env}.json → 환경 변수 → 명령줄) | 같은 순서, `config` 크레이트 | 옮김. 사용자 비밀(user secrets)·Key Vault는 버림 |
| `IHostEnvironment.EnvironmentName`, `DOTNET_ENVIRONMENT` | `Environment`, `APP_ENVIRONMENT`/`--environment` | 옮김 |
| `IOptions<T>` + `ValidateOnStart` | `Options` 트레이트 + `cx.options::<T>()`(등록 단계에서 바로 검증) | 옮김. 다시 읽기(`IOptionsMonitor`)는 버림. 설정이 바뀌면 다시 띄운다 |
| `ILogger`/`ILoggerFactory` + `Logging` 섹션 | `tracing` + `logging.level` | 옮김. 공급자 여럿(콘솔·EventLog 등)은 버림. 구독자는 fmt 하나 |
| `IServiceCollection`/`IServiceProvider`(실행 시점 DI) | 등록 단계 닫힘 안에서 앱이 직접 조립 | 버림. 빠진 등록이 실행 때에야 드러난다 |
| Scoped/Transient 수명 | 없음 | 버림. DI 컨테이너가 없다 |
| Windows 서비스·systemd 통합(`UseWindowsService`, `UseSystemd`) | 없음 | 버림. 필요한 앱이 수명 어댑터로 더한다 |

## 버린 대안

| 안 | 좋은 점 | 나쁜 점 | 버린 이유 |
|---|---|---|---|
| A. `tokio-graceful-shutdown` 0.20.0로 수명을 맡김 | 신호·유예·하위 시스템 오류 처리가 다 있다 | 하위 시스템이 동시에 시작한다. 등록 순서 시작·역순 멈춤이 없다. 설정·로깅·옵션은 따로다 | 필요한 순서 보장이 없다. 그 위에 순서를 얹으면 직접 짜는 것과 크기가 같다 |
| B. 설정 계층을 직접 짬 | 의존이 줄어든다 | 문자열 → 숫자 변환, 섹션 병합, 대소문자 맞춤, 환경 변수 구분자를 다 짜고 시험해야 한다 | `config` 0.15.27이 같은 일을 하고 유지된다 |
| C. `figment` 0.10.19 | 출처 추적이 좋다 | 마지막 버전이 오래됐다 | 유지 쪽에서 `config`를 골랐다 |
| D. TOML 설정 파일 | Rust 앱에서 흔하다 | `toml` 크레이트가 더 든다 | .NET의 `appsettings.json`과 같은 모양이면 대응이 바로 읽힌다 |
| E. 호스트가 실행 시점 DI 컨테이너도 가짐(.NET처럼) | .NET과 1:1 | 빠진 등록이 실행 때 드러난다 | 등록 단계에서 앱이 생성자로 조립하면 컴파일 시점에 드러난다 |
| F. 실패 정책을 호스트에 하나 | 단순 | 부가 워커 실패로 서버 전체가 멈추거나, 반대로 배달 워커가 죽어도 계속 돈다 | 서비스마다 정한다 |

## 결과

- 좋아지는 것:
  - 수명 코드 한 곳이 모든 앱에 같다. 전송·워커를 더하면 서비스 하나를 등록한다.
  - 시험(`tests/host.rs`, `tests/panics.rs`)이 다음을 보인다: 시작·역순 멈춤, 유예 안 종료와 유예 초과, 실패 정책, panic한 서비스가 있어도 이어지는 멈춤, 설정 우선순위, 잘못된 옵션이면 시작 거부.
- 나빠지거나 새로 지는 부담:
  - 바깥 크레이트가 든다: `config`, `tokio-util`, `tracing-subscriber`의 `env-filter`(정규식 엔진이 함께 든다).
  - Windows 콘솔 닫기는 OS가 주는 몇 초 안에서만 정상 종료한다.
- 다시 볼 조건:
  - 설정을 띄운 채 바꿔야 하는 앱이 생기면 옵션 다시 읽기를 더한다.
  - 서비스 사이 의존(A가 준비된 뒤 B)이 등록 순서로 모자라면 준비 신호를 더한다.
