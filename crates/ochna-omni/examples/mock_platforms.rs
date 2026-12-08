//! Local stand-ins for Telegram, a Facebook Page and Mastodon, for trying
//! `/omni` without real accounts:
//!
//! ```sh
//! cargo run -p ochna-omni --features test-support --example mock_platforms
//! ```
//!
//! It prints the base URLs and the credentials the mocks accept. Start the
//! server with `OCHNA_OMNI_TELEGRAM_API_BASE`, `OCHNA_OMNI_FACEBOOK_GRAPH_BASE`
//! and `OCHNA_OMNI_ALLOW_INSECURE_URLS=true` pointing at them (docs/omni.md).

use ochna_omni::testing::{MockFacebook, MockMastodon, MockTelegram};

#[tokio::main]
async fn main() {
    let tg = MockTelegram::start("123456:mock-bot-token", "-1001234").await;
    let fb = MockFacebook::start("1122334455", "mock-page-token", "v25.0").await;
    let ms = MockMastodon::start("mock-mastodon-token").await;
    println!(
        "Telegram  base {}  bot_token 123456:mock-bot-token  chat_id -1001234",
        tg.base_url()
    );
    println!(
        "Facebook  base {}  page_id 1122334455  page_access_token mock-page-token",
        fb.base_url()
    );
    println!(
        "Mastodon  instance_url {}  access_token mock-mastodon-token",
        ms.base_url()
    );
    println!();
    println!("export OCHNA_OMNI_TELEGRAM_API_BASE={}", tg.base_url());
    println!("export OCHNA_OMNI_FACEBOOK_GRAPH_BASE={}", fb.base_url());
    println!("export OCHNA_OMNI_ALLOW_INSECURE_URLS=true");
    println!();
    println!("Ctrl-C to stop. What the platforms received is printed every 5 seconds.");
    let mut last = (0, 0, 0);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let now = (tg.messages().len(), fb.posts().len(), ms.statuses().len());
        if now != last {
            println!(
                "telegram messages: {}, facebook posts: {}, mastodon statuses: {}",
                now.0, now.1, now.2
            );
            for m in tg.messages() {
                println!("  telegram #{}: {:?}", m.message_id, m.text.or(m.caption));
            }
            for p in fb.posts() {
                println!("  facebook {}: {:?}", p.id, p.message);
            }
            for s in ms.statuses() {
                println!("  mastodon {}: {:?}", s.id, s.text);
            }
            last = now;
        }
    }
}
