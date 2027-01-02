# Changelog

버전 규칙은 [README](README.md#버전-규칙)에 있다.

## 0.1.0

첫 버전. 라이선스는 `MIT OR Apache-2.0`이다.

- 서비스의 멈춤 토큰은 한꺼번에가 아니라 역순으로, 각자의 `stop` 직전에 취소된다. 멈추는 시간이 서비스별로 더해질 수 있으니 오래 걸릴 수 있는 서비스에는 `stop_timeout`을 정한다.
- 서비스의 `start`가 panic하면 `HostError::Start`로, `stop`이 panic하면 `stop`의 `Err`처럼 다룬다. 어느 쪽이든 나머지 서비스는 순서대로 멈춘다. 기록을 남기다 난 panic이나 쓰기 실패도 멈춤을 끊지 않는다.
- `HostError`와 `OnFailure`는 `#[non_exhaustive]`다. 나열해 `match`할 때 `_` 갈래를 둔다.
- `HostError::Services`는 원인 오류(`BoxError`)를 담고 `source`로 돌려준다. 글에는 원인이 나오지 않으므로 `source` 사슬까지 찍는다.

알려진 문제:

- 표준 출력이 막히면(읽지 않는 파이프) 기록을 남기는 스레드도 막혀, 종료 유예가 지나도 끝나지 않을 수 있다. 막히지 않는 writer를 `log_writer_with_guard`로 주면 피할 수 있다.
- 프로세스가 앞서 `tracing::subscriber::with_default`를 쓴 적이 있으면, 전역 구독자가 없어도 `log_writer*`로 준 writer를 쓰지 않고 표준 출력에 기록한다.
- 한 프로세스에서 호스트를 다시 만들면(`run`이 끝난 뒤, 또는 `build`가 실패한 뒤) 둘째 호스트도 첫 호스트의 writer로 기록한다. `log_writer_with_guard`로 준 guard는 이미 버려졌으므로 둘째 호스트의 기록이 알림 없이 사라질 수 있다. 다시 만드는 앱은 `log_writer_from`을 쓰고 guard를 `main`이 쥔다.
- Windows의 옛 콘솔 창(Windows Terminal이 아닌 것)에서는 색 코드가 글자로 보일 수 있다. 환경 변수 `NO_COLOR`를 두면 색을 쓰지 않는다.
- 종료 신호는 `run`이 돌기 시작할 때부터 듣는다. 그 전(`build`)에 온 신호는 정상 종료를 거치지 않는다.
- `panic = "abort"`로 빌드하면 서비스의 panic을 잡을 수 없다. 나머지 서비스를 멈추지 못하고 프로세스가 바로 끝난다.
- 앱 옵션의 정수 필드에 `true`·`on`·`yes`를 적으면 1, `false`·`off`·`no`를 적으면 0이 되고, 파일에 적은 소수는 반올림된다. 파일에 적은 소수나 `u64`보다 큰 수가 필드의 범위를 벗어나면 그 타입의 가장 가까운 끝값이 된다(`u64` 필드의 `-5.5`는 0). `bool` 필드에 적은 0이 아닌 수는 `true`다. 모두 `config` 크레이트의 변환이고, `validate`는 바뀐 뒤의 값을 본다. 틀린 값을 거부하려면 필드에 `#[serde(deserialize_with = "..")]`를 두고 `deserialize_any`로 적은 그대로의 타입을 본다. 호스트의 `host.shutdown_timeout_secs`는 그렇게 거부한다.
- 앱 옵션의 필드가 구조체일 때 그 자리에 배열을 적으면 필드 순서대로 읽는다(serde의 동작). 섹션 자체에 적은 배열은 거부한다.
- 옵션 값의 타입이 틀리면 오류에 섹션 이름(파일에서 온 값이면 파일 경로도)만 나오고 어느 키인지 나오지 않는다.
- 앞서 `log` 크레이트의 로거가 켜져 있으면, `log_writer*`로 준 writer를 쓰면서도 쓰지 않는다는 `warn`을 남긴다.
