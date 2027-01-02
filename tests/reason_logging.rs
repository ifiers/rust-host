//! 멈춘 까닭의 기록은 종료 코드를 정한 쪽을 남긴다.
//!
//! 시험마다 구독자를 따로 켜므로(`set_default`) 전역 구독자를 쓰는 시험과 다른 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::Host;

#[tokio::test]
async fn the_logged_reason_is_the_one_that_chose_the_exit_code() {
    // 신호와 멈춤 요청이 함께 오면 어느 쪽을 먼저 볼지 정해져 있지 않으므로 여러 번 본다.
    for _ in 0..32 {
        let host = Host::builder("both")
            .content_root(empty_root("both"))
            .env_vars(Vec::<(String, String)>::new())
            .logging(false)
            .build()
            .expect("host builds");
        let lifetime = host.lifetime();
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer({
                let captured = captured.clone();
                move || captured.clone()
            })
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let asked = lifetime.clone();
        host.run_until(async move {
            tokio::task::yield_now().await;
            asked.stop_with("new version", 76);
        })
        .await
        .expect("a clean stop");

        assert_eq!(lifetime.exit_code(), 76);
        let text = captured.text();
        assert!(text.contains("new version"), "got: {text}");
        assert!(!text.contains("shutdown signal received"), "got: {text}");
    }
}
