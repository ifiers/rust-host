//! 유예가 지나도 안 끝난 것을 이름으로 남긴다: 멈추지 못한 서비스와, 서비스가 띄운 일.
//!
//! 기록을 보려고 전역 구독자를 켜므로 따로 된 시험 바이너리에 둔다.

mod common;

use common::{Captured, empty_root};
use host::{BoxError, BoxFuture, Host, HostedService, StartContext, StopContext};

/// 띄운 일이 멈춤 토큰을 듣지 않는다. `stuck_stop`이면 `stop`도 끝나지 않는다.
struct Leaves {
    name: &'static str,
    stuck_stop: bool,
}

impl HostedService for Leaves {
    fn name(&self) -> &str {
        self.name
    }
    fn start<'a>(&'a mut self, cx: &'a StartContext) -> BoxFuture<'a, Result<(), BoxError>> {
        cx.spawn("pump", std::future::pending());
        cx.spawn("quick", async { Ok(()) });
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a mut self, _: &'a StopContext) -> BoxFuture<'a, Result<(), BoxError>> {
        let stuck = self.stuck_stop;
        Box::pin(async move {
            if stuck {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
}

async fn last_warning(services: &'static [(&'static str, bool)], captured: &Captured) -> String {
    let host = Host::builder("leftover")
        .content_root(empty_root("leftover"))
        .env_vars(Vec::<(String, String)>::new())
        .log_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .configure_services(move |_, to| {
            for &(name, stuck_stop) in services {
                to.add(Leaves { name, stuck_stop });
            }
            Ok(())
        })
        .build()
        .expect("host builds");
    host.run_until(tokio::time::sleep(std::time::Duration::from_secs(1)))
        .await
        .expect("runs");
    let text = captured.text();
    let last = text.lines().rfind(|line| line.contains("stopping anyway"));
    last.expect("gave up on something").to_owned()
}

#[tokio::test(start_paused = true)]
async fn what_is_left_after_the_grace_is_logged_by_name() {
    // 구독자는 첫 호스트가 한 번 켜고, 두 번째도 거기에 기록한다.
    let captured = Captured::default();

    let only_a_task = last_warning(&[("relay", false)], &captured).await;
    assert!(only_a_task.contains(r#"services=[]"#), "{only_a_task}");
    assert!(
        only_a_task.contains(r#"tasks=["relay/pump"]"#),
        "{only_a_task}"
    );

    // 이름이 같은 둘 가운데 하나만 멈췄어도 남은 하나는 빠지지 않는다.
    let same_name = last_warning(&[("twin", true), ("twin", false)], &captured).await;
    assert!(same_name.contains(r#"services=["twin"]"#), "{same_name}");
}
