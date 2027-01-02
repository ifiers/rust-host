//! `logging.level`의 낱말이 레벨이 아니면 시작을 거부한다. `EnvFilter`는 그런 낱말을 로그 대상(모듈)
//! 이름으로 보아, 오타 하나로 `ERROR`까지 꺼진 채 시작하게 된다.
//!
//! 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::empty_root;
use host::{Host, HostError};

fn build(level: &str) -> Result<Host, HostError> {
    Host::builder("logging-level")
        .content_root(empty_root("logging-level"))
        .env_vars([("APP__LOGGING__LEVEL", level)])
        .log_writer(std::io::sink)
        .build()
}

#[test]
fn levels_and_directives_that_end_in_a_level_are_accepted() {
    for level in [
        "off",
        "info",
        "WARN",
        "InFo",
        "0",
        "1",
        "2",
        "3",
        "4",
        "5",
        "info,",
        "info,my_app=debug",
        "info,my_app::store=DEBUG",
        "my_app=0",
    ] {
        assert!(build(level).is_ok(), "{level:?}: {:?}", build(level).err());
    }
}

#[test]
fn span_directives_are_left_to_the_filter() {
    for level in [
        "[span]",
        "[{field}]",
        "my_app[span]",
        "[span{a=1}]=debug",
        "info,my_app[span{a}]=trace",
    ] {
        assert!(build(level).is_ok(), "{level:?}: {:?}", build(level).err());
    }
    // `EnvFilter`가 쉼표에서 먼저 나누므로 필드가 둘인 것은 받지 않는다.
    assert!(build("[span{a=1,b=2}]=debug").is_err());
}

#[test]
fn a_word_that_is_not_a_level_refuses_to_start_and_says_how_to_write_it() {
    for (level, word) in [
        ("warning", "warning"),
        ("Information", "Information"),
        ("6", "6"),
        ("true", "true"),
        ("my_app", "my_app"),
        ("info,my_app", "my_app"),
        ("my_app=", "my_app="),
        (" info ", " info "),
        ("info, my_app=debug,warning", "warning"),
        ("   ", "   "),
    ] {
        let error = build(level).err().unwrap_or_else(|| panic!("{level:?}"));
        assert_eq!(error.exit_code(), 2, "{level:?}");
        let text = error.to_string();
        assert!(text.contains(&format!("{word:?}")), "{level:?}: {text}");
        assert!(text.contains("my_app=trace"), "{level:?}: {text}");
    }
}

#[test]
fn an_empty_level_refuses_to_start() {
    for level in ["", ","] {
        let error = build(level).err().unwrap_or_else(|| panic!("{level:?}"));
        assert_eq!(error.exit_code(), 2, "{level:?}");
        assert!(error.to_string().contains("is empty"), "{error}");
    }
}
