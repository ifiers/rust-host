# Changelog

버전 규칙은 [README](README.md#버전-규칙)에 있다.

## 0.1.0

첫 버전. 라이선스는 `MIT OR Apache-2.0`이다.

- `HostError`와 `OnFailure`는 `#[non_exhaustive]`다. 나열해 `match`할 때 `_` 갈래를 둔다.
- `HostError::Services`는 원인 오류(`BoxError`)를 담고 `source`로 돌려준다. 글에는 원인이 나오지 않으므로 `source` 사슬까지 찍는다.

알려진 문제:

- 표준 출력이 막히면(읽지 않는 파이프) 기록을 남기는 스레드도 막혀, 종료 유예가 지나도 끝나지 않을 수 있다. 막히지 않는 writer를 `log_writer_with_guard`로 주면 피할 수 있다.
- 서비스가 띄운 일이 `stop_with(까닭, 코드)`를 부르고 바로 `Err`를 돌려주면, 정한 코드 대신 실패(종료 코드 1)로 끝날 때가 있다. 코드를 정했으면 `Ok`를 돌려준다.
- 프로세스가 앞서 `tracing::subscriber::with_default`를 쓴 적이 있으면, 전역 구독자가 없어도 `log_writer*`로 준 writer를 쓰지 않고 표준 출력에 기록한다.
- 종료 신호는 첫 서비스의 `start`가 처음 기다릴 때부터 듣는다. 그 전에 온 신호는 정상 종료를 거치지 않는다.
- 서비스의 `start`나 `stop`이 panic하면 나머지 서비스의 `stop`이 불리지 않는다. `StartContext::spawn`으로 띄운 일의 panic은 실패로 다뤄진다.
- 앱 옵션의 정수 필드에 `true`·`on`·`yes`를 적으면 1, `false`·`off`·`no`를 적으면 0이 되고, 파일에 적은 소수는 반올림된다(`config` 크레이트의 변환). 호스트의 `host.shutdown_timeout_secs`는 거부한다. 앱 옵션은 `validate`에서 범위를 본다.
- 옵션 값의 타입이 틀리면 오류에 섹션 이름만 나오고 어느 키인지 나오지 않는다.
- 앞서 `log` 크레이트의 로거가 켜져 있으면, `log_writer*`로 준 writer를 쓰면서도 쓰지 않는다는 `warn`을 남긴다.
- 이름이 같은 서비스가 둘이면, 유예가 지났을 때 남은 서비스를 알리는 기록에서 빠질 수 있다.
