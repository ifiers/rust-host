//! 호스트 빌더: 설정 계층, 환경 이름, 옵션, 로깅, 등록 단계.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::{ErrorKind, IsTerminal};
use std::path::PathBuf;
use std::time::Duration;

use config::{Config, ConfigError, FileFormat, Format, Map, Source, Value, ValueKind};
use serde::de::{self, DeserializeOwned, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::writer::BoxMakeWriter;

use crate::HostError;
use crate::lifetime::Host;
use crate::service::Services;

/// 타입 있는 옵션 묶음(.NET `IOptions<T>` + `ValidateOnStart`).
///
/// 섹션이 없으면 빈 묶음에서 읽으므로 필드에 `#[serde(default)]`를 두면 기본값이 된다.
/// [`HostContext::options`]가 묶은 뒤 바로 `validate`를 부르고, 틀리면 시작을 거부한다.
///
/// 필드 이름도 소문자 snake_case로 둔다. 기본값·환경 변수·명령줄의 키는 소문자로 바뀌므로,
/// `rename_all = "camelCase"` 같은 필드는 파일로만 줄 수 있고 다른 계층의 값은 닿지 않는다.
/// `#[serde(deny_unknown_fields)]`를 두면 그런 값과 오타를 조용히 넘기지 않고 거부한다.
pub trait Options: DeserializeOwned {
    /// 설정 섹션 이름(소문자 snake_case). 예: `app`.
    const SECTION: &'static str;

    /// 값 사이의 규칙을 본다. `Err`의 글자가 시작 거부 까닭이 된다.
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

/// 환경 이름(.NET `IHostEnvironment.EnvironmentName`). 기본 `Production`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Environment(String);

impl Environment {
    /// 잘 알려진 이름(`Development`, `Staging`, `Production`)은 대소문자와 상관없이
    /// 파일 이름(`appsettings.Development.json`)과 같은 철자로 맞춘다. 대소문자를 가리는
    /// 파일 시스템에서 `development`가 그 파일을 놓치지 않게 하려는 것이다.
    fn named(name: String) -> Result<Self, HostError> {
        if name.is_empty() || name.trim() != name {
            return Err(HostError::Config(format!(
                "environment name {name:?} is empty or has surrounding spaces"
            )));
        }
        let known = ["Development", "Staging", "Production"]
            .into_iter()
            .find(|known| known.eq_ignore_ascii_case(&name));
        Ok(Self(known.map_or(name, str::to_owned)))
    }

    /// 이름.
    pub fn name(&self) -> &str {
        &self.0
    }

    /// `Development`인가(대소문자 무관).
    pub fn is_development(&self) -> bool {
        self.0.eq_ignore_ascii_case("development")
    }

    /// `Production`인가(대소문자 무관).
    pub fn is_production(&self) -> bool {
        self.0.eq_ignore_ascii_case("production")
    }
}

/// 등록 단계가 받는 것: 환경과 설정.
pub struct HostContext {
    environment: Environment,
    config: Config,
}

impl HostContext {
    /// 환경 이름.
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// 옵션 묶음을 읽고 검증한다. 틀리면 [`HostError::Options`]. 대소문자만 다른 섹션(파일의
    /// `"Logging"` 등)이 있어도 틀린 것이다. 두면 그 섹션이 통째로 무시된다. 섹션 자리에 객체가 아닌
    /// 것(배열, 값, `null`)이 있어도 그렇다.
    pub fn options<T: Options>(&self) -> Result<T, HostError> {
        let bad = |reason: String| HostError::Options {
            section: T::SECTION,
            reason,
        };
        // `SECTION`은 경로(`app.db`)일 수 있으므로 단계마다 본다.
        let mut place = Some(&self.config.cache);
        for part in T::SECTION.split('.') {
            let Some(ValueKind::Table(sections)) = place.map(|value| &value.kind) else {
                break;
            };
            if let Some(name) = sections
                .keys()
                .find(|name| name.as_str() != part && name.eq_ignore_ascii_case(part))
            {
                return Err(bad(format!("section is spelled {name:?}")));
            }
            place = sections.get(part);
        }
        // serde는 배열을 필드 순서대로 받는다. 두면 `[]`가 조용히 기본값이 된다.
        if place.is_some_and(|value| !matches!(value.kind, ValueKind::Table(_))) {
            return Err(bad("the section is not an object of keys".to_owned()));
        }
        let value: T = match self.config.get::<T>(T::SECTION) {
            Ok(value) => value,
            Err(config::ConfigError::NotFound(_)) => Config::default()
                .try_deserialize::<T>()
                .map_err(|e| bad(e.to_string()))?,
            Err(error) => return Err(bad(error.to_string())),
        };
        value.validate().map_err(bad)?;
        Ok(value)
    }

    /// 키 하나의 글자 값(예: `logging.level`). 없거나 글자로 바꿀 수 없으면(섹션, 배열, 틀린 키) `None`.
    /// 틀린 값을 가려야 하면 [`options`](Self::options)로 읽는다.
    pub fn get_string(&self, key: &str) -> Option<String> {
        self.config.get_string(key).ok()
    }
}

type Configure = Box<dyn FnOnce(&HostContext, &mut Services) -> Result<(), HostError>>;

/// writer와 함께 호스트가 쥘 것(예: `non_blocking`의 `WorkerGuard`).
pub(crate) struct LogGuard(Option<Box<dyn std::any::Any + Send>>);

impl Drop for LogGuard {
    fn drop(&mut self) {
        crate::quietly(|| drop(self.0.take()));
    }
}

type MakeLogWriter =
    Box<dyn FnOnce(&HostContext) -> Result<(BoxMakeWriter, Option<LogGuard>), HostError>>;

/// 호스트 빌더(.NET `HostApplicationBuilder`).
pub struct HostBuilder {
    name: String,
    args: Vec<String>,
    content_root: Option<PathBuf>,
    env_prefix: String,
    env_vars: Option<HashMap<String, String>>,
    defaults: Vec<(String, String)>,
    logging: bool,
    log_writer: Option<MakeLogWriter>,
    configure: Vec<Configure>,
}

/// 섹션 `host`.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HostOptions {
    /// 멈춤 전체의 유예(초).
    #[serde(deserialize_with = "whole_number")]
    shutdown_timeout_secs: u64,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            shutdown_timeout_secs: 10,
        }
    }
}

/// 정수만 받는다. `config`에 맡기면 `true`와 `on`은 1, 2.7은 3이 된다.
fn whole_number<'de, D: Deserializer<'de>>(value: D) -> Result<u64, D::Error> {
    struct Whole;

    impl Visitor<'_> for Whole {
        type Value = u64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a whole number")
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
            Ok(value)
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<u64, E> {
            u64::try_from(value).map_err(|_| E::invalid_value(Unexpected::Signed(value), &self))
        }

        // 환경 변수와 명령줄의 값은 글자로 온다.
        fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
            value
                .parse()
                .map_err(|_| E::invalid_value(Unexpected::Str(value), &self))
        }
    }

    value.deserialize_any(Whole)
}

impl Options for HostOptions {
    const SECTION: &'static str = "host";

    fn validate(&self) -> Result<(), String> {
        if !(1..=300).contains(&self.shutdown_timeout_secs) {
            return Err("shutdown_timeout_secs must be between 1 and 300".into());
        }
        Ok(())
    }
}

/// 섹션 `logging`.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LoggingOptions {
    /// `tracing_subscriber::EnvFilter` 지시문. 예: `info`, `info,my_app=debug`. [`log_filter`]가 본다.
    level: String,
}

impl Default for LoggingOptions {
    fn default() -> Self {
        Self {
            level: "info".into(),
        }
    }
}

impl Options for LoggingOptions {
    const SECTION: &'static str = "logging";
}

impl HostBuilder {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            args: Vec::new(),
            content_root: None,
            env_prefix: "APP".to_owned(),
            env_vars: None,
            defaults: Vec::new(),
            logging: true,
            log_writer: None,
            configure: Vec::new(),
        }
    }

    /// 명령줄(실행 파일 이름은 빼고). `--섹션.키=값` 또는 `--섹션.키 값`, `--environment=이름`.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// `appsettings*.json`을 찾는 폴더. 기본은 현재 폴더. 없는 폴더면 시작을 거부한다.
    #[must_use]
    pub fn content_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.content_root = Some(root.into());
        self
    }

    /// 환경 변수 머리. 기본 `APP`: 설정은 `APP__섹션__키`, 환경 이름은 `APP_ENVIRONMENT`.
    /// 이름의 대소문자는 가리지 않는다. 대소문자만 다른 이름이 둘 다 있으면(Linux) 대문자 쪽이 이긴다.
    #[must_use]
    pub fn env_prefix(mut self, prefix: &str) -> Self {
        self.env_prefix = prefix.to_owned();
        self
    }

    /// 프로세스 환경 변수 대신 이 표를 읽는다(시험용. 프로세스 환경을 바꾸지 않으려고).
    #[must_use]
    pub fn env_vars<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env_vars = Some(
            vars.into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        );
        self
    }

    /// 가장 아래 계층의 기본값 하나(키는 `섹션.키`).
    #[must_use]
    pub fn default_value(mut self, key: &str, value: &str) -> Self {
        self.defaults
            .push((key.to_ascii_lowercase(), value.to_owned()));
        self
    }

    /// 로깅 구독자를 켤지(기본 켬). 시험이 자기 구독자를 쓸 때 끈다. 끄면 `logging.level`의 지시문을
    /// 쓰지 않으므로 검사하지도 않는다. 섹션 `logging`의 모르는 키는 꺼도 거부한다.
    #[must_use]
    pub fn logging(mut self, enabled: bool) -> Self {
        self.logging = enabled;
        self
    }

    /// 기록을 표준 출력 대신 이 writer로 보낸다(색 없음). 파일에 쓰고 돌려 쓰기는 앱이 고른
    /// 라이브러리가 맡는다. 예: `tracing_appender::rolling::daily(폴더, "app.log")`, 막히지 않게
    /// 하려면 `tracing_appender::non_blocking`으로 감싸고 받은 guard를 `main`이 끝까지 쥔다(guard를
    /// 호스트에 맡기려면 [`log_writer_with_guard`](Self::log_writer_with_guard)).
    ///
    /// `.logging(false)`면 쓰지 않는다. 프로세스에 구독자가 이미 있으면(시험, 앱이 먼저 켬) 그것을
    /// 두고 이 writer는 버린 뒤 그 구독자로 `warn`을 남긴다.
    ///
    /// writer가 쓰지 못한 줄은 알림 없이 버린다.
    #[must_use]
    pub fn log_writer<W>(mut self, writer: W) -> Self
    where
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        self.log_writer = Some(Box::new(move |_| Ok((BoxMakeWriter::new(writer), None))));
        self
    }

    /// [`log_writer`](Self::log_writer)와 같되, 설정을 읽은 뒤 writer를 만든다(파일 경로, 크기
    /// 한도, 남길 개수 같은 값을 설정에서 고를 때). 설정 계층을 다 읽은 뒤, 등록 단계 전에 한 번
    /// 부른다. `Err`면 시작을 거부한다(예: `cx.options()?`의 [`HostError::Options`]).
    /// `.logging(false)`이거나 프로세스에 구독자가 이미 있으면 부르지 않는다.
    #[must_use]
    pub fn log_writer_from<W, F>(mut self, make: F) -> Self
    where
        F: FnOnce(&HostContext) -> Result<W, HostError> + 'static,
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        self.log_writer = Some(Box::new(move |cx| {
            make(cx).map(|writer| (BoxMakeWriter::new(writer), None))
        }));
        self
    }

    /// [`log_writer_from`](Self::log_writer_from)와 같되, writer와 함께 쥘 guard를 받는다. 호스트가
    /// guard를 쥐고 있다가 `run`이 마지막 기록("application stopped")을 남긴 뒤에 버린다. 그래서
    /// `main`이 guard를 따로 들 필요가 없다. `run` 없이 호스트를 버리거나
    /// 등록 단계가 실패해 `build`가 `Err`를 돌려주면 그때 버린다.
    ///
    /// guard를 버리면 그 writer의 기록도 끝난다(`non_blocking`이면 남은 줄을 쓰고 작업 스레드가
    /// 멈추며, 그 뒤 줄은 버려진다). `run`이 돌아온 뒤 `main`이 남기는 기록까지 그 writer로 보내야
    /// 하면 이 메서드 대신 [`log_writer_from`](Self::log_writer_from)을 쓰고 guard를 `main`이 쥔다.
    ///
    /// 한 프로세스에서 호스트를 다시 만들 때도 그렇게 한다. 구독자는 프로세스에 하나뿐이라 둘째 호스트도
    /// 첫 호스트의 writer로 기록한다. 그 guard가 이미 버려졌으면 둘째 호스트의 기록은 알림 없이 사라진다.
    ///
    /// ```ignore
    /// Host::builder("app").log_writer_with_guard(|cx| {
    ///     let options: LogFileOptions = cx.options()?;
    ///     let file = tracing_appender::rolling::daily(&options.dir, "app.log");
    ///     Ok(tracing_appender::non_blocking(file)) // (NonBlocking, WorkerGuard)
    /// })
    /// ```
    #[must_use]
    pub fn log_writer_with_guard<W, G, F>(mut self, make: F) -> Self
    where
        F: FnOnce(&HostContext) -> Result<(W, G), HostError> + 'static,
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
        G: Send + 'static,
    {
        self.log_writer = Some(Box::new(move |cx| {
            make(cx).map(|(writer, guard)| {
                (
                    BoxMakeWriter::new(writer),
                    Some(LogGuard(Some(Box::new(guard)))),
                )
            })
        }));
        self
    }

    /// 등록 단계: 옵션을 읽고, 조립(`compose`)하고, 호스티드 서비스를 등록한다. 여러 번 부르면 부른
    /// 순서대로 모두 돈다.
    #[must_use]
    pub fn configure_services(
        mut self,
        configure: impl FnOnce(&HostContext, &mut Services) -> Result<(), HostError> + 'static,
    ) -> Self {
        self.configure.push(Box::new(configure));
        self
    }

    /// 설정 계층 → 로깅 → 등록 단계. 틀린 설정·옵션이면 `Err`(시작 거부).
    pub fn build(self) -> Result<Host, HostError> {
        let env_vars = fold_case(match self.env_vars {
            Some(vars) => vars,
            None => process_env(&self.env_prefix)?,
        });
        // 밑줄이 둘이거나 기본값·파일에 적으면 설정 키 `environment`가 될 뿐이다. 두면 환경 이름이
        // 조용히 `Production`이 된다.
        if env_vars.contains_key(&format!("{}__environment", self.env_prefix.to_lowercase())) {
            return Err(HostError::Config(format!(
                "{0}__ENVIRONMENT is not read; the environment name is {0}_ENVIRONMENT",
                self.env_prefix
            )));
        }
        let cli = parse_args(&self.args)?;
        let environment = Environment::named(
            cli.iter()
                .rev() // 되풀이한 키는 뒤가 이긴다(다른 키와 같다)
                .find(|(k, _)| k == "environment")
                .map(|(_, v)| v.clone())
                .or_else(|| {
                    env_vars
                        .get(&environment_variable(&self.env_prefix))
                        .cloned()
                })
                .unwrap_or_else(|| "Production".to_owned()),
        )?;

        let root = match self.content_root {
            Some(root) if root.is_dir() => root,
            Some(root) => {
                return Err(HostError::Config(format!(
                    "content root {} is not a folder",
                    root.display()
                )));
            }
            None => std::env::current_dir().map_err(|e| HostError::Config(e.to_string()))?,
        };
        let config = layered_config(
            &self.defaults,
            &root,
            &environment,
            &self.env_prefix,
            env_vars,
            &cli,
        )?;
        let cx = HostContext {
            environment,
            config,
        };

        let host_options: HostOptions = cx.options()?;
        let logging: LoggingOptions = cx.options()?;
        let mut log_guard = None;
        if self.logging {
            // 틀린 지시문이면 writer를 만들기 전에 거부한다.
            let filter = log_filter(&logging.level)?;
            let writer = match self.log_writer {
                // 구독자가 이미 있으면 writer를 만들지 않는다(파일·쓰기 스레드를 헛되이 만들지 않게).
                Some(_) if tracing::dispatcher::has_been_set() => {
                    log!(
                        warn,
                        "a tracing subscriber was already set; log_writer is not used"
                    );
                    None
                }
                Some(make) => {
                    let (writer, guard) = make(&cx)?;
                    log_guard = guard;
                    Some(writer)
                }
                None => None,
            };
            init_logging(filter, writer);
        }

        let mut services = Services::default();
        for configure in self.configure {
            // guard는 여기서 `Err`로 돌아가며 버려진다. 부른 쪽은 그 writer로 남길 수 없어 여기서 남긴다.
            configure(&cx, &mut services).inspect_err(|error| {
                log!(error, error = %crate::chain(error), "service registration failed");
            })?;
        }
        log!(
            info,
            app = %self.name,
            environment = cx.environment.name(),
            services = services.len(),
            "host built"
        );
        Ok(Host::new(
            self.name,
            cx.environment,
            services,
            Duration::from_secs(host_options.shutdown_timeout_secs),
            log_guard,
        ))
    }
}

/// 환경 이름을 담는 환경 변수의 이름(소문자, [`fold_case`]의 열쇠).
fn environment_variable(prefix: &str) -> String {
    format!("{prefix}_ENVIRONMENT").to_lowercase()
}

/// 이름을 소문자로 모은다. 대소문자만 다른 이름이 여럿이면 바이트 순서로 앞선 것(대문자 쪽)이
/// 이긴다. 해시 순서에 맡기면 실행마다 달라진다.
fn fold_case(vars: HashMap<String, String>) -> HashMap<String, String> {
    let mut vars: Vec<_> = vars.into_iter().collect();
    vars.sort_unstable();
    let mut folded = HashMap::with_capacity(vars.len());
    for (key, value) in vars {
        folded.entry(key.to_lowercase()).or_insert(value);
    }
    folded
}

/// 프로세스 환경 변수. 이름이나 값이 유니코드가 아닌 것은 우리 설정(`prefix`)이면 시작을 거부하고,
/// 남의 것이면 건너뛴다(`std::env::vars`는 하나만 있어도 panic한다).
fn process_env(prefix: &str) -> Result<HashMap<String, String>, HostError> {
    // 읽을 때 이름의 대소문자를 가리지 않으므로 여기서도 가리지 않는다.
    let section = format!("{prefix}__").to_lowercase();
    let environment = environment_variable(prefix);
    let mut vars = HashMap::new();
    for (key, value) in std::env::vars_os() {
        if let (Some(key), Some(value)) = (key.to_str(), value.to_str()) {
            vars.insert(key.to_owned(), value.to_owned());
            continue;
        }
        let key = key.to_string_lossy();
        let name = key.to_lowercase();
        if name.starts_with(&section) || name == environment {
            return Err(HostError::Config(format!(
                "environment variable {key} is not valid Unicode"
            )));
        }
    }
    Ok(vars)
}

/// `--a.b=값`, `--a.b 값`을 `(a.b, 값)`으로. 키는 소문자.
fn parse_args(args: &[String]) -> Result<Vec<(String, String)>, HostError> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(switch) = arg.strip_prefix("--") else {
            return Err(HostError::Config(format!(
                "unexpected argument {arg:?}; use --section.key=value"
            )));
        };
        let (key, value) = match switch.split_once('=') {
            Some((key, value)) => (key.to_owned(), value.to_owned()),
            None => {
                // `--`로 시작하는 것은 값이 아니라 다음 스위치다. 그런 값은 `--키=값`으로 준다.
                let value = iter
                    .next()
                    .filter(|next| !next.starts_with("--"))
                    .ok_or_else(|| {
                        HostError::Config(format!("argument --{switch} needs a value"))
                    })?;
                (switch.to_owned(), value.clone())
            }
        };
        if key.is_empty() {
            return Err(HostError::Config(format!("empty key in {arg:?}")));
        }
        out.push((key.to_ascii_lowercase(), value));
    }
    Ok(out)
}

/// 키에 적는 가장 큰 배열 자리. `config`는 적은 자리까지 배열을 늘리므로, 한도가 없으면 큰 수 하나에
/// panic하거나 메모리가 바닥난다.
const MAX_INDEX: usize = 9999;

/// 한 계층의 키를 본다. 배열 자리는 `[0]`처럼 숫자만 적는다. `config`가 받는 `[00]`, `[-1]`, `[ 0 ]`까지
/// 받으면 한 자리의 철자가 여럿이라, 같은 자리를 두 번 적은 것을 알아채지 못한다.
///
/// 파일에는 키로 읽지 않는 이름(`$schema`, `note [draft]`)도 있다. 그런 이름은 보지 않는다.
///
/// 한 계층에서 같은 자리를 값(`a`), 섹션(`a.b`), 배열(`a[0]`) 가운데 둘 이상으로 적으면 거부한다.
/// `config`가 키를 해시 순서로 쌓아, 두면 어느 쪽이 남을지 실행마다 달라진다.
fn check_keys(keys: impl Iterator<Item = String>) -> Result<(), HostError> {
    // 숫자를 모두 0으로 바꾸어 모양만 본다. 그대로 읽으면 `isize`를 넘는 배열 자리도 키가 아닌 이름이 된다.
    let shape = |key: &String| key.replace(|c: char| c.is_ascii_digit(), "0");
    let keys: BTreeSet<String> = keys.filter(|key| parse_key(&shape(key)).is_ok()).collect();
    // 자리 → (바로 뒤에 오는 글자, 그렇게 적은 키). 값이면 뒤에 오는 글자가 없다.
    let mut uses: HashMap<&str, (Option<&str>, &str)> = HashMap::new();
    for key in &keys {
        for index in key
            .split('[')
            .skip(1)
            .filter_map(|rest| rest.split(']').next())
        {
            let digits_only = index.bytes().all(|b| b.is_ascii_digit());
            if !digits_only || (index.len() > 1 && index.starts_with('0')) {
                return Err(HostError::Config(format!(
                    "`{key}`: write an array index as a plain number, like `[0]`"
                )));
            }
            if index
                .parse()
                .map_or(true, |number: usize| number > MAX_INDEX)
            {
                return Err(HostError::Config(format!(
                    "`{key}`: an array index must be at most {MAX_INDEX}"
                )));
            }
        }
        let parents = key.match_indices(['.', '[']);
        let places = parents.map(|(at, next)| (&key[..at], Some(next)));
        for (place, next) in places.chain([(key.as_str(), None)]) {
            let (first_next, first) = *uses.entry(place).or_insert((next, key));
            if first_next != next {
                return Err(HostError::Config(format!(
                    "`{first}` and `{key}` cannot both be set"
                )));
            }
        }
    }
    Ok(())
}

/// 키를 경로로 읽을 수 있나. `config`는 읽지 못한 키를 오류 없이 아무도 읽지 않는 맨 위 키로 둔다.
fn parse_key(key: &str) -> Result<(), ConfigError> {
    Config::builder().set_default(key, "").map(drop)
}

/// 이미 읽어 검사한 설정. 파일 하나이거나 키 하나다(되풀이한 키는 뒤에 쌓은 것이 이긴다).
#[derive(Clone, Debug)]
struct Layer(Map<String, Value>);

impl Layer {
    /// 키 하나. 키를 경로로 읽을 수 없으면 `Err`.
    fn one(key: &str, value: &str, origin: Option<&String>) -> Result<Self, ConfigError> {
        parse_key(key)?;
        let value = Value::new(origin, ValueKind::String(value.to_owned()));
        Ok(Self(Map::from([(key.to_owned(), value)])))
    }
}

impl Source for Layer {
    fn clone_into_box(&self) -> Box<dyn Source + Send + Sync> {
        Box::new(self.clone())
    }

    fn collect(&self) -> Result<Map<String, Value>, ConfigError> {
        Ok(self.0.clone())
    }
}

/// 한 객체에 같은 키가 두 번 나오지 않는 JSON. 값은 버린다.
struct UniqueKeys;

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Self)
    }
}

impl<'de> Visitor<'de> for UniqueKeys {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut list: A) -> Result<Self, A::Error> {
        while list.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut object: A) -> Result<Self, A::Error> {
        let mut keys = BTreeSet::new();
        while let Some((key, _)) = object.next_entry::<String, Self>()? {
            if let Some(twice) = keys.replace(key) {
                return Err(de::Error::custom(format!("{twice:?} is written twice")));
            }
        }
        Ok(self)
    }
}

fn layered_config(
    defaults: &[(String, String)],
    root: &std::path::Path,
    environment: &Environment,
    prefix: &str,
    env_vars: HashMap<String, String>,
    cli: &[(String, String)],
) -> Result<Config, HostError> {
    let config_error = |e: config::ConfigError| HostError::Config(e.to_string());
    let env_section = format!("{prefix}__").to_lowercase();
    let environment_ignored = |place: &str| {
        HostError::Config(format!(
            "`environment` is not read from {place}; set the environment name with {}_ENVIRONMENT or --environment",
            prefix.to_uppercase()
        ))
    };
    if defaults
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("environment"))
    {
        return Err(environment_ignored("default values"));
    }
    check_keys(defaults.iter().map(|(key, _)| key.clone()))?;
    // 키 → (이름, 값).
    let mut from_env = BTreeMap::new();
    for (name, value) in BTreeMap::from_iter(env_vars) {
        let Some(key) = name.strip_prefix(&env_section) else {
            continue;
        };
        let key = key.replace("__", ".");
        let name = name.to_uppercase();
        if let Some((other, _)) = from_env.insert(key, (name.clone(), value)) {
            return Err(HostError::Config(format!(
                "environment variables {other} and {name} are the same setting"
            )));
        }
    }
    check_keys(from_env.keys().cloned())?;
    // 환경 이름은 설정에 넣지 않으므로 섹션 `environment`와 겹치지 않는다.
    let settings = cli.iter().filter(|(key, _)| key != "environment");
    check_keys(settings.map(|(key, _)| key.clone()))?;
    let file = |name: String| {
        let path = root.join(&name);
        // `required(false)`는 읽지 못하는 파일(권한, 잠금)도 없는 것으로 친다. 정말 없을 때만 건너뛴다.
        match std::fs::read(&path) {
            Ok(bytes) => {
                // `config`는 틀린 바이트를 U+FFFD로 바꾸어 깨진 값을 읽는다.
                let text = std::str::from_utf8(&bytes).map_err(|e| {
                    HostError::Config(format!("{} is not UTF-8: {e}", path.display()))
                })?;
                // `config`는 되풀이한 키 가운데 마지막 것만 남긴다. BOM은 건너뛴다.
                let text = text.trim_start_matches('\u{feff}');
                let place = path.display().to_string();
                serde_json::from_str::<UniqueKeys>(text)
                    .map_err(|e| HostError::Config(format!("{place}: {e}")))?;
                // `config`의 `File`은 파일을 다시 읽는다. 검사한 글을 그대로 쓰고, 오류 글에 나올 경로를 준다.
                let top = FileFormat::Json
                    .parse(Some(&place), text)
                    .map_err(|e| HostError::Config(format!("{place}: {e}")))?;
                if top.iter().any(|(key, value)| {
                    key.eq_ignore_ascii_case("environment")
                        && !matches!(value.kind, ValueKind::Table(_))
                }) {
                    return Err(environment_ignored(&place));
                }
                // `config`는 파일의 맨 위 키도 경로(`a.b`)로 읽는다.
                check_keys(top.keys().cloned())?;
                Ok(Some(Layer(top)))
            }
            // 대상이 없는 링크도 `NotFound`다. 링크가 있으면 파일을 둔 것으로 본다.
            Err(e) if e.kind() == ErrorKind::NotFound && path.symlink_metadata().is_err() => {
                // 대소문자를 가리는 파일 시스템에서 철자가 다른 파일을 조용히 건너뛰지 않는다.
                let names = std::fs::read_dir(root).into_iter().flatten().flatten();
                let other = names
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .find(|other| other.eq_ignore_ascii_case(&name));
                match other {
                    Some(other) => Err(HostError::Config(format!(
                        "found {other} but the file to read is {name}"
                    ))),
                    None => Ok(None),
                }
            }
            Err(e) => Err(HostError::Config(format!(
                "cannot read {}: {e}",
                path.display()
            ))),
        }
    };
    let mut layers = Vec::new();
    for (key, value) in defaults {
        layers.push(Layer::one(key, value, None).map_err(config_error)?);
    }
    layers.extend(file("appsettings.json".to_owned())?);
    layers.extend(file(format!("appsettings.{}.json", environment.name()))?);
    let environment_variables = "the environment".to_owned();
    for (key, (name, value)) in &from_env {
        let layer = Layer::one(key, value, Some(&environment_variables)).map_err(|_| {
            HostError::Config(format!("environment variable {name} is not a setting key"))
        })?;
        layers.push(layer);
    }
    for (key, value) in cli.iter().filter(|(key, _)| key != "environment") {
        layers.push(Layer::one(key, value, None).map_err(config_error)?);
    }
    Config::builder()
        .add_source(layers)
        .build()
        .map_err(config_error)
}

/// `logging.level`을 `EnvFilter`로. 지시문은 레벨(`info`)이나 `대상=레벨`이어야 한다.
///
/// `EnvFilter`는 레벨이 아닌 낱말(`warning`)을 대상 이름으로, 빈 값을 아무것도 켜지 않음으로 보아,
/// `ERROR`까지 꺼진 채 시작하게 된다. span을 고르는 지시문(`[..]`)은 `EnvFilter`에 맡긴다.
fn log_filter(level: &str) -> Result<EnvFilter, HostError> {
    let filter = EnvFilter::try_new(level)
        .map_err(|e| HostError::Config(format!("logging.level {level:?}: {e}")))?;
    let mut directives = level.split(',').filter(|d| !d.is_empty()).peekable();
    if directives.peek().is_none() {
        return Err(HostError::Config("logging.level is empty".to_owned()));
    }
    for directive in directives.filter(|d| !d.contains('[')) {
        let ends_in = directive.rsplit('=').next().unwrap_or_default();
        // `LevelFilter`는 빈 글자를 `error`로 읽는다(`my_app=`).
        if ends_in.is_empty() || ends_in.parse::<LevelFilter>().is_err() {
            return Err(HostError::Config(format!(
                "logging.level {level:?}: {directive:?} has no level (off, error, warn, info, debug, trace, 0-5); \
                 to turn on one module write it like \"info,my_app=trace\""
            )));
        }
    }
    Ok(filter)
}

fn init_logging(filter: EnvFilter, writer: Option<BoxMakeWriter>) {
    // 이미 켜져 있으면(같은 프로세스의 시험) 그대로 둔다.
    let fmt = tracing_subscriber::fmt()
        .with_env_filter(filter)
        // 켜 두면 쓰지 못할 때 표준 오류에 알리는데, 그것도 닫혀 있으면 기록을 남기던 코드가 panic한다.
        .log_internal_errors(false)
        .with_target(false);
    match writer {
        Some(writer) => {
            if fmt.with_ansi(false).with_writer(writer).try_init().is_err() {
                log!(
                    warn,
                    "a tracing subscriber was already set; log_writer is not used"
                );
            }
        }
        None => {
            // 터미널이면 기본값을 둔다(색을 켜되 환경 변수 `NO_COLOR`를 따른다).
            // 진짜 터미널에서만 드러나 자동 시험은 없다.
            let _ = if std::io::stdout().is_terminal() {
                fmt.try_init()
            } else {
                fmt.with_ansi(false).try_init()
            };
        }
    }
}
